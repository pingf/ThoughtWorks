//! Builds a compact summary of a task's saved DuckDB conversation history so that
//! resuming an older conversation in a fresh agent session (`session/new`) carries
//! prior context seamlessly across every agent driver (Claude, Codex, Copilot,
//! Antigravity, ACP, etc.).

use crate::model::AgentEntry;

/// Maximum total characters for the compact history block prepended to the first prompt.
const MAX_TOTAL_CHARS: usize = 12_000;
/// Maximum characters kept for a single user message in the compact summary.
const MAX_USER_CHARS: usize = 1_200;
/// Maximum characters kept for a single assistant reply in the compact summary.
const MAX_AGENT_CHARS: usize = 1_600;
/// Maximum distinct tool names listed per turn.
const MAX_TOOLS_PER_TURN: usize = 8;

struct Turn {
    user: Option<String>,
    tools: Vec<String>,
    assistant: Vec<String>,
}

fn clip(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_owned();
    }
    let prefix: String = trimmed.chars().take(max_chars).collect();
    format!("{prefix}…")
}

fn format_turn(index: usize, turn: &Turn) -> String {
    let mut parts = Vec::new();
    if let Some(u) = &turn.user
        && !u.is_empty()
    {
        parts.push(format!("User ({index}): {}", clip(u, MAX_USER_CHARS)));
    }
    if !turn.tools.is_empty() {
        let shown: Vec<&str> = turn.tools.iter().take(MAX_TOOLS_PER_TURN).map(String::as_str).collect();
        let more = turn.tools.len().saturating_sub(shown.len());
        if more > 0 {
            parts.push(format!("Tools: {}, (+{more} more)", shown.join(", ")));
        } else {
            parts.push(format!("Tools: {}", shown.join(", ")));
        }
    }
    if !turn.assistant.is_empty() {
        let joined = turn.assistant.join("\n");
        let clipped = clip(&joined, MAX_AGENT_CHARS);
        if !clipped.is_empty() {
            parts.push(format!("Assistant ({index}): {clipped}"));
        }
    }
    parts.join("\n")
}

/// Formats prior conversation `entries` (excluding the brand-new user prompt being sent now)
/// into a bounded `<previous_conversation_summary>` block. Returns `None` when there is no
/// meaningful prior conversation.
pub(crate) fn build_compact_history(entries: &[AgentEntry]) -> Option<String> {
    let mut turns: Vec<Turn> = Vec::new();
    for entry in entries {
        match entry {
            AgentEntry::User { text, .. } => {
                let text = text.trim();
                if text.is_empty() {
                    continue;
                }
                turns.push(Turn { user: Some(text.to_owned()), tools: Vec::new(), assistant: Vec::new() });
            }
            AgentEntry::Agent { text } => {
                let text = text.trim();
                if text.is_empty() {
                    continue;
                }
                if turns.is_empty() {
                    turns.push(Turn { user: None, tools: Vec::new(), assistant: Vec::new() });
                }
                turns.last_mut().unwrap().assistant.push(text.to_owned());
            }
            AgentEntry::Tool { title, .. } => {
                let title = title.trim();
                if title.is_empty() {
                    continue;
                }
                if turns.is_empty() {
                    turns.push(Turn { user: None, tools: Vec::new(), assistant: Vec::new() });
                }
                let tools = &mut turns.last_mut().unwrap().tools;
                let short = clip(title, 60);
                if !tools.contains(&short) {
                    tools.push(short);
                }
            }
            _ => {}
        }
    }

    let formatted: Vec<String> = turns
        .iter()
        .enumerate()
        .map(|(i, t)| format_turn(i + 1, t))
        .filter(|s| !s.is_empty())
        .collect();
    if formatted.is_empty() {
        return None;
    }

    let header = "<previous_conversation_summary>\n\
This conversation is resuming from saved session history in a fresh agent session.\n\
Continue seamlessly from this context without asking the user to repeat prior details.\n\n";
    let footer = "\n</previous_conversation_summary>";
    let budget = MAX_TOTAL_CHARS.saturating_sub(header.len() + footer.len());

    let total: usize = formatted.iter().map(|s| s.len() + 2).sum();
    let body = if total <= budget {
        formatted.join("\n\n")
    } else if formatted.len() == 1 {
        clip(&formatted[0], budget)
    } else {
        // Always keep the first turn (initial user goal) + as many recent turns as fit.
        let first = &formatted[0];
        let mut remaining = budget.saturating_sub(first.len() + 64);
        let mut tail: Vec<&str> = Vec::new();
        for block in formatted[1..].iter().rev() {
            if block.len() + 2 > remaining && !tail.is_empty() {
                break;
            }
            remaining = remaining.saturating_sub(block.len() + 2);
            tail.push(block);
        }
        tail.reverse();
        let omitted = formatted.len().saturating_sub(1 + tail.len());
        let mut sections = Vec::with_capacity(tail.len() + 2);
        sections.push(first.as_str());
        let omitted_note;
        if omitted > 0 {
            omitted_note = format!("… ({omitted} earlier turn(s) omitted for brevity) …");
            sections.push(omitted_note.as_str());
        }
        sections.extend(tail);
        sections.join("\n\n")
    };

    Some(format!("{header}{body}{footer}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(text: &str) -> AgentEntry {
        AgentEntry::User {
            text: text.into(),
            attachments: Vec::new(),
            images: Vec::new(),
            sent_ms: None,
            done_ms: None,
            steered: false,
            recovery: None,
            retry_attempt: None,
        }
    }

    fn agent(text: &str) -> AgentEntry {
        AgentEntry::Agent { text: text.into() }
    }

    fn tool(title: &str) -> AgentEntry {
        AgentEntry::Tool {
            id: "t1".into(),
            title: title.into(),
            kind: "read".into(),
            status: crate::model::AgentToolStatus::Completed,
            locations: Vec::new(),
            images: Vec::new(),
            output: None,
            diffs: Vec::new(),
            started_ms: None,
            ended_ms: None,
            command: None,
            description: None,
        }
    }

    #[test]
    fn empty_entries_return_none() {
        assert!(build_compact_history(&[]).is_none());
    }

    #[test]
    fn formats_user_tools_and_assistant_turns() {
        let entries = vec![
            user("Add SOCKS5 proxy support"),
            tool("read_file proxy_tunnel.rs"),
            agent("I implemented SOCKS5h tunneling in proxy_tunnel.rs."),
        ];
        let summary = build_compact_history(&entries).expect("summary");
        assert!(summary.starts_with("<previous_conversation_summary>"));
        assert!(summary.contains("User (1): Add SOCKS5 proxy support"));
        assert!(summary.contains("Tools: read_file proxy_tunnel.rs"));
        assert!(summary.contains("Assistant (1): I implemented SOCKS5h tunneling"));
        assert!(summary.ends_with("</previous_conversation_summary>"));
    }

    #[test]
    fn long_history_keeps_first_and_most_recent_turns_within_budget() {
        let mut entries = Vec::new();
        for i in 0..30 {
            entries.push(user(&format!("Turn {i}: {}", "x".repeat(400))));
            entries.push(agent(&format!("Reply {i}: {}", "y".repeat(400))));
        }
        let summary = build_compact_history(&entries).expect("summary");
        assert!(summary.len() <= MAX_TOTAL_CHARS + 200);
        assert!(summary.contains("Turn 0:"));
        assert!(summary.contains("Turn 29:"));
        assert!(summary.contains("omitted for brevity"));
    }
}
