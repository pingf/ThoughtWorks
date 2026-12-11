//! Key names for the `press` tool: `Enter`, `a`, `Control+A`, `Meta+Shift+K`, …
use anyhow::{Result, bail};

pub const ALT: i64 = 1;
pub const CONTROL: i64 = 2;
pub const META: i64 = 4;
pub const SHIFT: i64 = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Key {
    pub key: String,
    pub code: String,
    pub key_code: i64,
    /// Inserted text for printable keys without Control/Meta/Alt.
    pub text: Option<String>,
    pub modifiers: i64,
}

pub fn parse(spec: &str) -> Result<Key> {
    let spec = spec.trim();
    if spec.is_empty() {
        bail!("key must not be empty");
    }
    // `+` alone or as the last part means the plus key: "Control++".
    let (prefix, main) = match spec.strip_suffix("++") {
        Some(rest) => (rest, "+"),
        None => spec.rsplit_once('+').filter(|(_, k)| !k.is_empty()).unwrap_or(("", spec)),
    };
    let mut modifiers = 0;
    for part in prefix.split('+').filter(|p| !p.is_empty()) {
        modifiers |= match part.to_ascii_lowercase().as_str() {
            "alt" | "option" => ALT,
            "control" | "ctrl" => CONTROL,
            "meta" | "cmd" | "command" | "super" => META,
            "shift" => SHIFT,
            "controlormeta" => {
                if cfg!(target_os = "macos") {
                    META
                } else {
                    CONTROL
                }
            }
            other => bail!("unknown modifier {other:?}"),
        };
    }
    let (key, code, key_code, text) = named(main)
        .or_else(|| printable(main, modifiers & SHIFT != 0))
        .ok_or_else(|| anyhow::anyhow!("unknown key {main:?}"))?;
    let text = text.filter(|_| modifiers & (CONTROL | META | ALT) == 0);
    Ok(Key { key, code, key_code, text, modifiers })
}

type Parts = (String, String, i64, Option<String>);

fn named(name: &str) -> Option<Parts> {
    let lower = name.to_ascii_lowercase();
    let (key, code, key_code, text): (&str, &str, i64, Option<&str>) = match lower.as_str() {
        "enter" | "return" => ("Enter", "Enter", 13, Some("\r")),
        "tab" => ("Tab", "Tab", 9, None),
        "escape" | "esc" => ("Escape", "Escape", 27, None),
        "backspace" => ("Backspace", "Backspace", 8, None),
        "delete" | "del" => ("Delete", "Delete", 46, None),
        "space" | " " => (" ", "Space", 32, Some(" ")),
        "arrowup" | "up" => ("ArrowUp", "ArrowUp", 38, None),
        "arrowdown" | "down" => ("ArrowDown", "ArrowDown", 40, None),
        "arrowleft" | "left" => ("ArrowLeft", "ArrowLeft", 37, None),
        "arrowright" | "right" => ("ArrowRight", "ArrowRight", 39, None),
        "home" => ("Home", "Home", 36, None),
        "end" => ("End", "End", 35, None),
        "pageup" => ("PageUp", "PageUp", 33, None),
        "pagedown" => ("PageDown", "PageDown", 34, None),
        "insert" => ("Insert", "Insert", 45, None),
        _ => {
            let n: i64 = lower.strip_prefix('f')?.parse().ok().filter(|n| (1..=12).contains(n))?;
            let name = format!("F{n}");
            return Some((name.clone(), name, 111 + n, None));
        }
    };
    Some((key.into(), code.into(), key_code, text.map(str::to_owned)))
}

fn printable(name: &str, shift: bool) -> Option<Parts> {
    let mut chars = name.chars();
    let c = chars.next()?;
    if chars.next().is_some() || c.is_control() {
        return None;
    }
    let (code, key_code) = match c.to_ascii_uppercase() {
        u @ 'A'..='Z' => (format!("Key{u}"), u as i64),
        d @ '0'..='9' => (format!("Digit{d}"), d as i64),
        _ => (String::new(), 0),
    };
    let c = if shift && c.is_ascii_lowercase() { c.to_ascii_uppercase() } else { c };
    Some((c.to_string(), code, key_code, Some(c.to_string())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_named_keys() {
        let enter = parse("Enter").unwrap();
        assert_eq!((enter.key.as_str(), enter.key_code, enter.text.as_deref()), ("Enter", 13, Some("\r")));
        assert_eq!(parse("arrowdown").unwrap().code, "ArrowDown");
        assert_eq!(parse("F5").unwrap().key_code, 116);
        assert!(parse("F13").is_err());
    }

    #[test]
    fn parses_characters_and_shift() {
        let a = parse("a").unwrap();
        assert_eq!((a.code.as_str(), a.key_code, a.text.as_deref()), ("KeyA", 65, Some("a")));
        assert_eq!(parse("Shift+a").unwrap().text.as_deref(), Some("A"));
        assert_eq!(parse("中").unwrap().text.as_deref(), Some("中"));
    }

    #[test]
    fn parses_modifier_combinations() {
        let select_all = parse("Control+A").unwrap();
        assert_eq!(select_all.modifiers, CONTROL);
        assert_eq!(select_all.text, None);
        assert_eq!(parse("Meta+Shift+k").unwrap().modifiers, META | SHIFT);
        let plus = parse("Control++").unwrap();
        assert_eq!((plus.key.as_str(), plus.modifiers), ("+", CONTROL));
        assert_eq!(parse("+").unwrap().key, "+");
        assert!(parse("Hyper+a").is_err());
        assert!(parse("NotAKey").is_err());
        assert!(parse("").is_err());
    }
}
