//! Resilient JSON extraction, non-standard JSON repair, and schema validation for
//! ThoughtReverie distillation outputs (L1 meditation, L2/L3 tiered distillation, and
//! pre-summary envelopes).
//!
//! Coding agents and LLMs occasionally emit non-standard JSON: prose before/after the
//! payload, multiple fenced blocks, trailing commas, JS/JSONC comments, raw newlines or
//! invalid backslash escapes inside strings (e.g. `\d`, `\_`), `null` where an empty
//! string/array is expected, `snake_case` keys, stringified confidence values, or string
//! `sourceRefs`. This module repairs syntax deterministically, validates the converted
//! structure, and rejects unrelated JSON snippets instead of silently applying garbage.

use ide_agent::MemorySourceRef;
use ide_core::error::ErrorKind;
use ide_core::{IdeError, IdeResult};
use serde_json::{Map, Value};
use std::collections::HashSet;

/// A parsed and validated ThoughtReverie plan together with diagnostics about any
/// syntax repair or skipped/normalized entries.
#[derive(Debug, Clone)]
pub(crate) struct ParsedJsonPlan<T> {
    pub(crate) plan: T,
    pub(crate) repaired: bool,
    pub(crate) warnings: Vec<String>,
}

/// Extracts candidate JSON payloads from `raw`, tries strict JSON first and then
/// deterministic non-standard JSON repair, and validates each candidate with `convert`.
///
/// Candidates that parse as JSON but fail `convert` (e.g. an unrelated `{ "status": "ok" }`
/// snippet inside agent commentary) are skipped so we keep searching for the real plan.
pub(crate) fn parse_and_validate<T, F>(
    raw: &str,
    err_prefix: &str,
    mut convert: F,
) -> IdeResult<ParsedJsonPlan<T>>
where
    F: FnMut(&Value) -> Result<(T, Vec<String>), String>,
{
    let cleaned = raw.trim().trim_start_matches('\u{FEFF}').trim();
    if cleaned.is_empty() {
        return Err(IdeError::new(ErrorKind::Protocol, format!("{err_prefix}: model output was empty")));
    }

    let candidates = collect_candidates(cleaned);
    let mut last_validation_err: Option<String> = None;
    let mut last_parse_err: Option<String> = None;

    // Pass 1: strict JSON on each candidate.
    for cand in &candidates {
        match serde_json::from_str::<Value>(cand) {
            Ok(val) => match convert(&val) {
                Ok((plan, warnings)) => {
                    return Ok(ParsedJsonPlan { plan, repaired: false, warnings });
                }
                Err(reason) => last_validation_err = Some(reason),
            },
            Err(err) => {
                if last_parse_err.is_none() {
                    last_parse_err = Some(err.to_string());
                }
            }
        }
    }

    // Pass 2: deterministic non-standard JSON repair (comments, trailing commas,
    // unescaped control chars / invalid escapes in strings, single quotes, unquoted keys,
    // Python/JS literals, smart quotes).
    for cand in &candidates {
        let repaired = repair_non_standard_json(cand);
        if repaired == *cand {
            continue;
        }
        match serde_json::from_str::<Value>(&repaired) {
            Ok(val) => match convert(&val) {
                Ok((plan, mut warnings)) => {
                    warnings.insert(0, "Repaired non-standard JSON from model output".into());
                    return Ok(ParsedJsonPlan { plan, repaired: true, warnings });
                }
                Err(reason) => last_validation_err = Some(reason),
            },
            Err(err) => last_parse_err = Some(err.to_string()),
        }
    }

    // Pass 3: recover modestly truncated JSON (e.g. hit max_output_tokens mid-tail) by
    // closing open strings/containers after repair; `convert` still validates every op.
    for cand in &candidates {
        let repaired = repair_non_standard_json(cand);
        let closed = close_truncated_json(&repaired);
        if closed == repaired {
            continue;
        }
        if let Ok(val) = serde_json::from_str::<Value>(&closed) {
            match convert(&val) {
                Ok((plan, mut warnings)) => {
                    warnings.insert(0, "Recovered truncated non-standard JSON from model output".into());
                    return Ok(ParsedJsonPlan { plan, repaired: true, warnings });
                }
                Err(reason) => last_validation_err = Some(reason),
            }
        }
    }

    let detail = last_validation_err
        .or(last_parse_err)
        .unwrap_or_else(|| "no valid JSON object found".into());
    Err(IdeError::new(ErrorKind::Protocol, format!("{err_prefix} ({detail})")))
}

/// Collects candidate JSON substrings in priority order:
/// 1. Full trimmed text (when it starts with `{` or `[`).
/// 2. Fenced code blocks (`json`/`json5`/`jsonc` preferred, scanned last-to-first so a
///    final agent reply beats earlier intermediate commentary, plus unclosed trailing fences).
/// 3. Balanced top-level `{ ... }` / `[ ... ]` spans found by a string-aware scanner (last-to-first).
/// 4. Outermost `{ ... }` fallback.
fn collect_candidates(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut push = |s: &str| {
        let t = s.trim();
        if !t.is_empty() && seen.insert(t.to_owned()) {
            out.push(t.to_owned());
        }
    };

    if text.starts_with('{') || text.starts_with('[') {
        push(text);
    }

    let (json_fences, other_fences) = extract_fenced_blocks(text);
    for blk in json_fences.into_iter().rev() {
        push(&blk);
    }
    for blk in other_fences.into_iter().rev() {
        push(&blk);
    }

    let balanced = extract_balanced_spans(text);
    for span in balanced.into_iter().rev() {
        push(&span);
    }

    if let (Some(first), Some(last)) = (text.find('{'), text.rfind('}'))
        && last > first
    {
        push(&text[first..=last]);
    }
    if let Some(first) = text.find('{') {
        push(&text[first..]);
    }
    drop(push);
    if out.is_empty() {
        out.push(text.to_owned());
    }
    out
}

fn extract_fenced_blocks(text: &str) -> (Vec<String>, Vec<String>) {
    let mut json_blocks = Vec::new();
    let mut other_blocks = Vec::new();
    let mut rest = text;

    while let Some(open_idx) = rest.find("```") {
        let after_ticks = &rest[open_idx + 3..];
        let (lang, body_start) = match after_ticks.find('\n') {
            Some(nl) => (after_ticks[..nl].trim().to_ascii_lowercase(), nl + 1),
            None => break,
        };
        let body = &after_ticks[body_start..];
        let is_json_lang = matches!(lang.as_str(), "json" | "jsonc" | "json5" | "javascript" | "js");
        if let Some(close_idx) = body.find("```") {
            let content = body[..close_idx].trim();
            if !content.is_empty() {
                if is_json_lang {
                    json_blocks.push(content.to_owned());
                } else {
                    other_blocks.push(content.to_owned());
                }
            }
            rest = &body[close_idx + 3..];
        } else {
            // Unclosed trailing fence (e.g. model stopped at max_output_tokens).
            let content = body.trim();
            if !content.is_empty() {
                if is_json_lang {
                    json_blocks.push(content.to_owned());
                } else {
                    other_blocks.push(content.to_owned());
                }
            }
            break;
        }
    }

    (json_blocks, other_blocks)
}

/// Scans `text` for balanced top-level `{ ... }` and `[ ... ]` slices while respecting
/// string literals and escape sequences.
fn extract_balanced_spans(text: &str) -> Vec<String> {
    let mut spans = Vec::new();
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    while i < len {
        let b = bytes[i];
        if b != b'{' && b != b'[' {
            i += 1;
            continue;
        }
        let start = i;
        let mut stack: Vec<u8> = vec![if b == b'{' { b'}' } else { b']' }];
        i += 1;
        let mut in_str: Option<u8> = None;
        let mut escaped = false;

        while i < len && !stack.is_empty() {
            let c = bytes[i];
            if let Some(q) = in_str {
                if escaped {
                    escaped = false;
                } else if c == b'\\' {
                    escaped = true;
                } else if c == q {
                    in_str = None;
                }
                i += 1;
                continue;
            }
            match c {
                b'"' | b'\'' => in_str = Some(c),
                b'/' if i + 1 < len && bytes[i + 1] == b'/' => {
                    i += 2;
                    while i < len && bytes[i] != b'\n' {
                        i += 1;
                    }
                    continue;
                }
                b'/' if i + 1 < len && bytes[i + 1] == b'*' => {
                    i += 2;
                    while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                        i += 1;
                    }
                    i = (i + 2).min(len);
                    continue;
                }
                b'{' => stack.push(b'}'),
                b'[' => stack.push(b']'),
                b'}' | b']' => {
                    if stack.last() == Some(&c) {
                        stack.pop();
                    } else {
                        break;
                    }
                }
                _ => {}
            }
            i += 1;
        }

        if stack.is_empty() && i > start + 1 {
            if let Some(slice) = text.get(start..i) {
                spans.push(slice.to_owned());
            }
        } else {
            // Rewind right past `start` so a later valid object isn't skipped.
            i = start + 1;
        }
    }

    spans
}

/// Repairs common non-standard JSON quirks emitted by LLMs into strict RFC 8259 JSON.
pub(crate) fn repair_non_standard_json(input: &str) -> String {
    let input = input.trim().trim_start_matches('\u{FEFF}');
    let pass1 = normalize_tokens_and_strings(input);
    let pass2 = quote_unquoted_keys(&pass1);
    strip_trailing_commas(&pass2)
}

fn normalize_tokens_and_strings(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let len = chars.len();
    let mut out = String::with_capacity(input.len() + 32);
    let mut i = 0usize;

    while i < len {
        let ch = chars[i];
        match ch {
            // Strip `// ...` line comments outside strings.
            '/' if i + 1 < len && chars[i + 1] == '/' => {
                i += 2;
                while i < len && chars[i] != '\n' {
                    i += 1;
                }
            }
            // Strip `/* ... */` block comments outside strings.
            '/' if i + 1 < len && chars[i + 1] == '*' => {
                i += 2;
                while i + 1 < len && !(chars[i] == '*' && chars[i + 1] == '/') {
                    i += 1;
                }
                i = (i + 2).min(len);
            }
            // Double-quoted (or smart double-quoted) string literal.
            '"' | '\u{201C}' => {
                let smart = ch == '\u{201C}';
                out.push('"');
                i += 1;
                while i < len {
                    let c = chars[i];
                    if c == '\\' {
                        if i + 1 >= len {
                            out.push_str("\\\\");
                            i += 1;
                            break;
                        }
                        let next = chars[i + 1];
                        match next {
                            '"' | '\\' | '/' | 'b' | 'f' | 'n' | 'r' | 't' => {
                                out.push('\\');
                                out.push(next);
                                i += 2;
                            }
                            'u' if i + 5 < len && chars[i + 2..i + 6].iter().all(|h| h.is_ascii_hexdigit()) => {
                                out.push('\\');
                                out.push('u');
                                for h in &chars[i + 2..i + 6] {
                                    out.push(*h);
                                }
                                i += 6;
                            }
                            '\n' => {
                                // Line continuation inside string -> escaped newline.
                                out.push_str("\\n");
                                i += 2;
                            }
                            '\r' => {
                                out.push_str("\\n");
                                i += if i + 2 < len && chars[i + 2] == '\n' { 3 } else { 2 };
                            }
                            '\'' => {
                                // `\'` is invalid JSON escape; literal apostrophe needs no backslash.
                                out.push('\'');
                                i += 2;
                            }
                            _ => {
                                // Preserve literal backslash for invalid JSON escapes like `\d`, `\_`, `\$`.
                                out.push_str("\\\\");
                                out.push(next);
                                i += 2;
                            }
                        }
                    } else if c == '"' || (smart && c == '\u{201D}') {
                        out.push('"');
                        i += 1;
                        break;
                    } else if c == '\n' {
                        out.push_str("\\n");
                        i += 1;
                    } else if c == '\r' {
                        out.push_str("\\r");
                        i += 1;
                    } else if c == '\t' {
                        out.push_str("\\t");
                        i += 1;
                    } else if (c as u32) < 0x20 {
                        out.push_str(&format!("\\u{:04x}", c as u32));
                        i += 1;
                    } else {
                        out.push(c);
                        i += 1;
                    }
                }
            }
            // Single-quoted (or smart single-quoted) string literal outside double quotes.
            '\'' | '\u{2018}' => {
                let smart = ch == '\u{2018}';
                out.push('"');
                i += 1;
                while i < len {
                    let c = chars[i];
                    if c == '\\' && i + 1 < len {
                        let next = chars[i + 1];
                        match next {
                            '\'' => {
                                out.push('\'');
                                i += 2;
                            }
                            '"' => {
                                out.push_str("\\\"");
                                i += 2;
                            }
                            '\\' | '/' | 'b' | 'f' | 'n' | 'r' | 't' => {
                                out.push('\\');
                                out.push(next);
                                i += 2;
                            }
                            'u' if i + 5 < len && chars[i + 2..i + 6].iter().all(|h| h.is_ascii_hexdigit()) => {
                                out.push('\\');
                                out.push('u');
                                for h in &chars[i + 2..i + 6] {
                                    out.push(*h);
                                }
                                i += 6;
                            }
                            _ => {
                                out.push_str("\\\\");
                                out.push(next);
                                i += 2;
                            }
                        }
                    } else if c == '\'' || (smart && c == '\u{2019}') {
                        out.push('"');
                        i += 1;
                        break;
                    } else if c == '"' {
                        out.push_str("\\\"");
                        i += 1;
                    } else if c == '\n' {
                        out.push_str("\\n");
                        i += 1;
                    } else if c == '\r' {
                        out.push_str("\\r");
                        i += 1;
                    } else if c == '\t' {
                        out.push_str("\\t");
                        i += 1;
                    } else if (c as u32) < 0x20 {
                        out.push_str(&format!("\\u{:04x}", c as u32));
                        i += 1;
                    } else {
                        out.push(c);
                        i += 1;
                    }
                }
            }
            // Bare identifiers outside strings: fix Python/JS literals (`True`, `False`, `None`, `undefined`, `NaN`, `Infinity`).
            c if c.is_ascii_alphabetic() || c == '_' || c == '$' => {
                let start = i;
                while i < len && (chars[i].is_ascii_alphanumeric() || chars[i] == '_' || chars[i] == '$') {
                    i += 1;
                }
                let word: String = chars[start..i].iter().collect();
                // Peek past whitespace: if followed by `:`, it's an object key (handled in pass 2).
                let mut k = i;
                while k < len && chars[k].is_whitespace() {
                    k += 1;
                }
                let is_key = k < len && chars[k] == ':';
                if is_key {
                    out.push_str(&word);
                } else {
                    match word.as_str() {
                        "True" => out.push_str("true"),
                        "False" => out.push_str("false"),
                        "None" | "undefined" | "NaN" | "Infinity" => out.push_str("null"),
                        _ => out.push_str(&word),
                    }
                }
            }
            '\u{201D}' => {
                out.push('"');
                i += 1;
            }
            '\u{00A0}' => {
                out.push(' ');
                i += 1;
            }
            _ => {
                out.push(ch);
                i += 1;
            }
        }
    }

    out
}

/// Quotes bare JS-style object keys (`{ key: 1, foo_bar: 2 }` -> `{ "key": 1, "foo_bar": 2 }`)
/// without modifying content inside double-quoted strings.
fn quote_unquoted_keys(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let len = chars.len();
    let mut out = String::with_capacity(input.len() + 16);
    let mut i = 0usize;
    let mut expect_key = false;

    while i < len {
        let ch = chars[i];
        if ch == '"' {
            out.push('"');
            i += 1;
            let mut escaped = false;
            while i < len {
                let c = chars[i];
                out.push(c);
                i += 1;
                if escaped {
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == '"' {
                    break;
                }
            }
            expect_key = false;
            continue;
        }

        if expect_key && (ch.is_ascii_alphabetic() || ch == '_' || ch == '$') {
            let start = i;
            while i < len && (chars[i].is_ascii_alphanumeric() || chars[i] == '_' || chars[i] == '$' || chars[i] == '-') {
                i += 1;
            }
            let mut k = i;
            while k < len && chars[k].is_whitespace() {
                k += 1;
            }
            let word: String = chars[start..i].iter().collect();
            if k < len && chars[k] == ':' {
                out.push('"');
                out.push_str(&word);
                out.push('"');
            } else {
                out.push_str(&word);
            }
            expect_key = false;
            continue;
        }

        match ch {
            '{' | ',' => {
                out.push(ch);
                expect_key = true;
            }
            c if c.is_whitespace() => out.push(c),
            _ => {
                out.push(ch);
                expect_key = false;
            }
        }
        i += 1;
    }

    out
}

/// Removes trailing commas immediately preceding `}` or `]` outside double-quoted strings.
fn strip_trailing_commas(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let len = chars.len();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;

    while i < len {
        let ch = chars[i];
        if ch == '"' {
            out.push('"');
            i += 1;
            let mut escaped = false;
            while i < len {
                let c = chars[i];
                out.push(c);
                i += 1;
                if escaped {
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == '"' {
                    break;
                }
            }
            continue;
        }
        if ch == ',' {
            let mut k = i + 1;
            while k < len && chars[k].is_whitespace() {
                k += 1;
            }
            if k < len && matches!(chars[k], '}' | ']') {
                i += 1;
                continue;
            }
        }
        out.push(ch);
        i += 1;
    }

    out
}

/// Closes an unclosed string and open `{` / `[` stack on truncated JSON output.
fn close_truncated_json(input: &str) -> String {
    let trimmed = input.trim();
    if !(trimmed.starts_with('{') || trimmed.starts_with('[')) {
        return input.to_owned();
    }
    let mut stack: Vec<char> = Vec::new();
    let mut in_str = false;
    let mut escaped = false;

    for ch in trimmed.chars() {
        if in_str {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        match ch {
            '"' => in_str = true,
            '{' => stack.push('}'),
            '[' => stack.push(']'),
            '}' | ']' => {
                if stack.last() == Some(&ch) {
                    stack.pop();
                }
            }
            _ => {}
        }
    }

    if !in_str && stack.is_empty() {
        return input.to_owned();
    }

    let mut out = trimmed.to_owned();
    if in_str {
        if escaped {
            out.pop();
        }
        out.push('"');
    }
    // Trim dangling colon/comma before closing containers.
    let mut clean = out.trim_end().to_owned();
    while clean.ends_with(',') {
        clean.pop();
        clean = clean.trim_end().to_owned();
    }
    if clean.ends_with(':') {
        clean.push_str("null");
    }
    while let Some(closing) = stack.pop() {
        clean.push(closing);
    }
    strip_trailing_commas(&clean)
}

// ── Value extraction & validation helpers ────────────────────────────────────

/// Unwraps one optional envelope layer (`{ "plan": ... }`, `{ "result": ... }`, `{ "data": ... }`,
/// `{ "output": ... }`) when the outer object doesn't directly contain any `expected_keys`.
pub(crate) fn unwrap_plan_object<'a>(val: &'a Value, expected_keys: &[&str]) -> Option<&'a Map<String, Value>> {
    let obj = val.as_object()?;
    if has_any_key(obj, expected_keys) {
        return Some(obj);
    }
    for wrapper in ["plan", "result", "data", "output", "response", "distillation"] {
        if let Some(inner) = get_field(obj, &[wrapper]).and_then(Value::as_object)
            && has_any_key(inner, expected_keys)
        {
            return Some(inner);
        }
    }
    None
}

pub(crate) fn has_any_key(obj: &Map<String, Value>, keys: &[&str]) -> bool {
    keys.iter().any(|k| obj.keys().any(|ok| ok.eq_ignore_ascii_case(k)))
}

pub(crate) fn get_field<'a>(obj: &'a Map<String, Value>, names: &[&str]) -> Option<&'a Value> {
    for name in names {
        if let Some(v) = obj.get(*name) {
            return Some(v);
        }
    }
    for name in names {
        if let Some((_, v)) = obj.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)) {
            return Some(v);
        }
    }
    None
}

/// Coerces a JSON string, array of strings, or simple scalar/object into a trimmed `String`.
/// `null` cleanly maps to `""`.
pub(crate) fn value_to_text(val: Option<&Value>) -> String {
    let Some(v) = val else { return String::new() };
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.trim().to_owned(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Array(items) => items
            .iter()
            .map(|item| value_to_text(Some(item)))
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Object(map) => {
            // Structured generalizability / answer objects: format key/value lines cleanly.
            let mut parts = Vec::new();
            for (k, sub) in map {
                let text = value_to_text(Some(sub));
                if !text.is_empty() {
                    parts.push(format!("{k}: {text}"));
                }
            }
            parts.join("; ")
        }
    }
}

/// Coerces a JSON array of strings (or objects with a `key`/`name`/`text` field) OR a
/// comma/semicolon-separated string into a deduplicated `Vec<String>`.
pub(crate) fn value_to_string_list(val: Option<&Value>, max_items: usize) -> Vec<String> {
    let Some(v) = val else { return Vec::new() };
    let mut raw_items: Vec<String> = Vec::new();
    match v {
        Value::Null => {}
        Value::String(s) => {
            for part in s.split([',', ';', '，', '；']) {
                let t = part.trim().trim_start_matches('#').trim();
                if !t.is_empty() {
                    raw_items.push(t.to_owned());
                }
            }
        }
        Value::Array(arr) => {
            for item in arr {
                match item {
                    Value::String(s) => {
                        let t = s.trim().trim_start_matches('#').trim();
                        if !t.is_empty() {
                            raw_items.push(t.to_owned());
                        }
                    }
                    Value::Object(map) => {
                        let text = value_to_text(get_field(map, &["key", "name", "title", "id", "text"]));
                        if !text.is_empty() {
                            raw_items.push(text);
                        }
                    }
                    Value::Number(n) => raw_items.push(n.to_string()),
                    _ => {}
                }
            }
        }
        _ => {}
    }

    let mut out = Vec::new();
    for item in raw_items {
        if out.len() >= max_items {
            break;
        }
        if !out.iter().any(|e: &String| e.eq_ignore_ascii_case(&item)) {
            out.push(item);
        }
    }
    out
}

/// Parses a confidence score from a float (`0.88`), percentage number (`88` -> `0.88`),
/// numeric string (`"0.88"`, `"88%"`), or qualitative label (`"high"`, `"medium"`, `"low"`).
pub(crate) fn value_to_confidence(val: Option<&Value>) -> Option<f64> {
    let v = val?;
    let raw = match v {
        Value::Number(n) => n.as_f64()?,
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return None;
            }
            if let Some(pct) = trimmed.strip_suffix('%') {
                pct.trim().parse::<f64>().ok()? / 100.0
            } else if let Ok(num) = trimmed.parse::<f64>() {
                num
            } else {
                match trimmed.to_ascii_lowercase().as_str() {
                    "very_high" | "very high" => 0.92,
                    "high" => 0.85,
                    "medium" | "moderate" => 0.72,
                    "low" => 0.55,
                    _ => return None,
                }
            }
        }
        _ => return None,
    };
    if !raw.is_finite() || raw <= 0.0 {
        return None;
    }
    let scaled = if raw > 1.0 && raw <= 100.0 { raw / 100.0 } else { raw };
    Some(scaled.clamp(0.1, 0.99))
}

/// Validates and normalizes a memory operation action. Returns `None` for non-mutating
/// or unrecognized actions (e.g. `"skip"`, `"noop"`, `"ignore"`) so they are never
/// accidentally persisted as upserts.
pub(crate) fn normalize_memory_action(raw: &str, has_content: bool) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "upsert" | "create" | "update" | "add" | "save" | "merge" | "promote" | "refine" => Some("upsert"),
        "delete" | "remove" | "prune" | "drop" => Some("delete"),
        "" if has_content => Some("upsert"),
        _ => None,
    }
}

/// Validates and normalizes a wiki operation action.
pub(crate) fn normalize_wiki_action(raw: &str, has_body: bool) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "create" | "new" | "add" => Some("create"),
        "update" | "edit" | "modify" | "refine" | "upsert" => Some("update"),
        "" if has_body => Some("upsert"),
        _ => None,
    }
}

/// Rejects placeholder / degenerate content strings emitted by confused models.
pub(crate) fn is_meaningful_memory_text(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.chars().count() < 8 {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    !matches!(lower.as_str(), "n/a" | "none" | "null" | "undefined" | "todo" | "tbd" | "..." | "placeholder")
}

/// Tolerantly parses `sourceRefs` whether the LLM returned full `MemorySourceRef` objects
/// or loose shorthand strings like `"wiki:page-id"`, `"session:task-1"`, or `"https://..."`.
pub(crate) fn value_to_source_refs(val: Option<&Value>) -> Vec<MemorySourceRef> {
    let Some(arr) = val.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr.iter().take(10) {
        if let Ok(sr) = serde_json::from_value::<MemorySourceRef>(item.clone())
            && !sr.id.trim().is_empty()
        {
            out.push(sr);
            continue;
        }
        match item {
            Value::String(s) => {
                let t = s.trim();
                if t.is_empty() {
                    continue;
                }
                let (kind, id, uri) = if t.starts_with("http://") || t.starts_with("https://") {
                    ("web", t.to_owned(), Some(t.to_owned()))
                } else if let Some((k, rest)) = t.split_once(':') {
                    let k_low = k.trim().to_ascii_lowercase();
                    let kind = match k_low.as_str() {
                        "wiki" => "wiki",
                        "session" | "chat" => "session",
                        "web" | "url" => "web",
                        _ => "reference",
                    };
                    (kind, rest.trim().to_owned(), None)
                } else {
                    ("reference", t.to_owned(), None)
                };
                if !id.is_empty() {
                    out.push(MemorySourceRef {
                        kind: kind.into(),
                        id: id.clone(),
                        title: id,
                        uri,
                        excerpt: None,
                        project_key: None,
                        project_name: None,
                        recorded_ms: None,
                    });
                }
            }
            Value::Object(map) => {
                let id = value_to_text(get_field(map, &["id", "uri", "url", "key", "title"]));
                if id.is_empty() {
                    continue;
                }
                let kind = {
                    let k = value_to_text(get_field(map, &["kind", "type"]));
                    if k.is_empty() { "reference".to_owned() } else { k }
                };
                let title = {
                    let t = value_to_text(get_field(map, &["title", "name", "id"]));
                    if t.is_empty() { id.clone() } else { t }
                };
                let uri = {
                    let u = value_to_text(get_field(map, &["uri", "url"]));
                    (!u.is_empty()).then_some(u)
                };
                let excerpt = {
                    let ex = value_to_text(get_field(map, &["excerpt", "snippet", "summary"]));
                    (!ex.is_empty()).then_some(ex)
                };
                out.push(MemorySourceRef {
                    kind,
                    id,
                    title,
                    uri,
                    excerpt,
                    project_key: None,
                    project_name: None,
                    recorded_ms: None,
                });
            }
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repairs_comments_trailing_commas_invalid_escapes_and_raw_newlines() {
        let raw = r#"Here is my analysis (`{ "ignored": true }` was just a note).

```json
{
  // L3 distillation result
  reflection: "Distilled principle with regex \d+ and \_underscore
and a raw newline inside string.",
  'hotTopics': ['rust', 'duckdb',],
  "memoryOps": [
    {
      "action": "upsert",
      "scope": "global",
      "confidence": "88%",
      "key": "single_owner_db",
      "question": "How to avoid lock errors?",
      "answer": "Use one process.",
      "extra": None,
      "ok": True,
    },
  ],
}
```"#;

        let parsed = parse_and_validate(raw, "test", |val| {
            let obj = unwrap_plan_object(val, &["reflection", "memoryOps", "memory_ops"])
                .ok_or_else(|| "not a plan".to_owned())?;
            let ops = get_field(obj, &["memoryOps", "memory_ops"])
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            Ok((ops, Vec::new()))
        })
        .expect("should repair and parse non-standard JSON");

        assert!(parsed.repaired);
        assert_eq!(parsed.plan.len(), 1);
        assert_eq!(parsed.plan[0]["key"], "single_owner_db");
        assert_eq!(value_to_confidence(parsed.plan[0].get("confidence")), Some(0.88));
    }

    #[test]
    fn rejects_unrelated_json_and_picks_later_valid_fenced_block() {
        let raw = "Step 1 checked tool output:\n```json\n{\"status\": \"ok\", \"count\": 3}\n```\n\nFinal plan:\n```json\n{\"reflection\": \"Kept concise.\", \"memoryOps\": []}\n```";
        let parsed = parse_and_validate(raw, "test", |val| {
            let obj = unwrap_plan_object(val, &["reflection", "memoryOps"])
                .ok_or_else(|| "missing plan keys".to_owned())?;
            Ok((value_to_text(get_field(obj, &["reflection"])), Vec::new()))
        })
        .unwrap();

        assert!(!parsed.repaired);
        assert_eq!(parsed.plan, "Kept concise.");
    }

    #[test]
    fn recovers_truncated_json_at_eof() {
        let raw = r#"```json
{
  "reflection": "Distilled cleanly",
  "memoryOps": [
    {
      "action": "upsert",
      "key": "valid_op",
      "question": "How should retries work?",
      "answer": "Use bounded exponential backoff with jitter."
    }
  "#;
        let parsed = parse_and_validate(raw, "test", |val| {
            let obj = unwrap_plan_object(val, &["reflection", "memoryOps"])
                .ok_or_else(|| "missing plan keys".to_owned())?;
            let ops = get_field(obj, &["memoryOps"]).and_then(Value::as_array).cloned().unwrap_or_default();
            Ok((ops, Vec::new()))
        })
        .unwrap();

        assert!(parsed.repaired);
        assert_eq!(parsed.plan.len(), 1);
        assert_eq!(parsed.plan[0]["key"], "valid_op");
    }

    #[test]
    fn rejects_completely_unrelated_json_object() {
        let raw = r#"{"error": "rate_limit_exceeded", "retryAfter": 30}"#;
        let err = parse_and_validate(raw, "plan invalid", |val| {
            let _obj = unwrap_plan_object(val, &["reflection", "memoryOps", "memory_ops"])
                .ok_or_else(|| "missing expected ThoughtReverie plan fields".to_owned())?;
            Ok(((), Vec::new()))
        })
        .unwrap_err();
        assert!(err.message.contains("missing expected ThoughtReverie plan fields"));
    }
}
