//! `[[wikilink]]` parsing (Obsidian syntax).

/// One link in a page body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedLink {
    /// The page named: `Title` of `[[Title#Heading|Shown]]`.
    pub target: String,
    /// `Heading` of `[[Title#Heading]]`.
    pub anchor: Option<String>,
    /// `wikilink`, or `embed` for `![[...]]`.
    pub kind: &'static str,
    /// 1-based line of the link.
    pub line: i32,
}

/// The links of `body`, skipping fenced and inline code.
pub fn parse_links(body: &str) -> Vec<ParsedLink> {
    let mut out = Vec::new();
    for (i, line) in content_lines(body) {
        let bytes = line.as_bytes();
        let mut at = 0;
        while at < bytes.len() {
            if bytes[at] == b'`' {
                at = code_end(line, at);
                continue;
            }
            if line[at..].starts_with("[[") {
                let Some(close) = line[at + 2..].find("]]") else { break };
                let inner = &line[at + 2..at + 2 + close];
                let embed = at > 0 && bytes[at - 1] == b'!';
                let name = inner.split('|').next().unwrap_or_default();
                let (target, anchor) = match name.split_once('#') {
                    Some((t, a)) => (t.trim(), Some(a.trim().to_owned()).filter(|a| !a.is_empty())),
                    None => (name.trim(), None),
                };
                if !target.is_empty() {
                    out.push(ParsedLink {
                        target: target.to_owned(),
                        anchor,
                        kind: if embed { "embed" } else { "wikilink" },
                        line: i,
                    });
                }
                at += 2 + close + 2;
                continue;
            }
            at += line[at..].chars().next().map_or(1, char::len_utf8);
        }
    }
    out
}

/// Prose lines shared by link parsing and unlinked-mention discovery.
fn content_lines(body: &str) -> impl Iterator<Item = (i32, &str)> {
    let mut fence: Option<(u8, usize)> = None;
    body.lines().enumerate().filter_map(move |(index, line)| {
        let trimmed = line.trim_start();
        let marker = trimmed.as_bytes().first().copied().unwrap_or_default();
        let count = trimmed.bytes().take_while(|b| *b == marker).count();
        if let Some((open, length)) = fence {
            if marker == open && count >= length && trimmed[count..].trim().is_empty() {
                fence = None;
            }
            return None;
        }
        if matches!(marker, b'`' | b'~') && count >= 3 {
            fence = Some((marker, count));
            return None;
        }
        if line.starts_with("    ") || line.starts_with('\t') {
            return None;
        }
        Some((index as i32 + 1, line))
    })
}

/// End of a Markdown code span, including multi-backtick delimiters.
fn code_end(line: &str, start: usize) -> usize {
    let length = line[start..].bytes().take_while(|b| *b == b'`').count();
    let mut at = start + length;
    while at < line.len() {
        let Some(next) = line[at..].find('`') else { break };
        at += next;
        let closing = line[at..].bytes().take_while(|b| *b == b'`').count();
        at += closing;
        if closing == length {
            return at;
        }
    }
    line.len()
}

/// Names are already lowercased; emit each matching prose line once.
pub(super) fn unlinked_mentions<'a>(body: &'a str, names: &'a [String]) -> impl Iterator<Item = (i32, &'a str)> {
    content_lines(body).filter(move |(_, line)| {
        let mut prose = String::with_capacity(line.len());
        let mut at = 0;
        while at < line.len() {
            let rest = &line[at..];
            let ch = rest.chars().next().unwrap();
            if ch == '`' {
                at = code_end(line, at);
                prose.push(' ');
                continue;
            }
            if rest.starts_with("[[") {
                at += rest.find("]]").map_or(rest.len(), |end| end + 2);
                prose.push(' ');
                continue;
            }
            // Markdown link labels, reference labels, destinations and autolinks are linked text.
            if ch == '[' && let Some(end) = rest.find(']') {
                at += end + 1;
                if let Some(open @ ('(' | '[')) = line[at..].chars().next() {
                    let close = if open == '(' { ')' } else { ']' };
                    let mut nesting = 0;
                    for (offset, ch) in line[at..].char_indices() {
                        if ch == open { nesting += 1; }
                        if ch == close { nesting -= 1; }
                        if nesting == 0 {
                            at += offset + ch.len_utf8();
                            break;
                        }
                    }
                }
                prose.push(' ');
                continue;
            }
            if ch == '<' && let Some(end) = rest.find('>') {
                at += end + 1;
                prose.push(' ');
                continue;
            }
            prose.push(ch);
            at += ch.len_utf8();
        }
        let prose = prose.to_lowercase();
        names.iter().any(|name| prose.match_indices(name.as_str()).any(|(start, _)| {
            let end = start + name.len();
            let word = |ch: char| (ch.is_alphanumeric() || ch == '_')
                && !matches!(ch, '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{9fff}' | '\u{ac00}'..='\u{d7af}');
            (!name.chars().next().is_some_and(word) || !prose[..start].chars().next_back().is_some_and(word))
                && (!name.chars().next_back().is_some_and(word) || !prose[end..].chars().next().is_some_and(word))
        }))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_targets_anchors_aliases_and_embeds_outside_code() {
        let body = "See [[DuckDB]] and [[Hybrid search#RRF|fusion]].\n\
                    ![[diagram]] `[[not a link]]`\n\
                    ```\n[[inside fence]]\n```\n\
                    中文 [[知识库]] [[]] [[#only anchor]]";
        let links = parse_links(body);
        let got: Vec<_> = links.iter().map(|l| (l.target.as_str(), l.anchor.as_deref(), l.kind, l.line)).collect();
        assert_eq!(
            got,
            [
                ("DuckDB", None, "wikilink", 1),
                ("Hybrid search", Some("RRF"), "wikilink", 1),
                ("diagram", None, "embed", 2),
                ("知识库", None, "wikilink", 6),
            ]
        );
    }
}
