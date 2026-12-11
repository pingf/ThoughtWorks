//! Extraction and synchronization of agent session context (inputs & outputs) into
//! the shared DuckDB vectorized store (`ide_store::agent_context::AgentContextRepo`).

use crate::model::{AgentEntry, AgentStatus};
use crate::storage::TaskState;
use ide_store::agent_context::{ContextEntryInput, SessionContextInput};
use std::path::Path;

const MAX_THOUGHT_CHARS: usize = 500;
const MAX_TOOL_OUTPUT_CHARS: usize = 350;
/// Maximum size of a coalesced consecutive `tool` or `thought` group (fits in one 1,200-char chunk).
const MAX_COMPACT_GROUP_CHARS: usize = 1_100;

fn push_compact_entry(out: &mut Vec<ContextEntryInput>, role: &str, text: String, recorded_ms: f64) {
    if text.is_empty() {
        return;
    }
    if matches!(role, "tool" | "thought")
        && let Some(prev) = out.last_mut()
        && prev.role == role
    {
        let prev_chars = prev.text.chars().count();
        let next_chars = text.chars().count();
        if prev_chars + next_chars + 2 <= MAX_COMPACT_GROUP_CHARS {
            prev.text.push_str("\n\n");
            prev.text.push_str(&text);
            if recorded_ms.is_finite() && recorded_ms > prev.recorded_ms {
                prev.recorded_ms = recorded_ms;
            }
            return;
        }
    }
    out.push(ContextEntryInput { role: role.to_owned(), text, recorded_ms });
}

pub(crate) fn status_label(status: AgentStatus) -> &'static str {
    match status {
        AgentStatus::Starting => "starting",
        AgentStatus::Running => "running",
        AgentStatus::NeedsInput => "needsInput",
        AgentStatus::Ready => "ready",
        AgentStatus::Failed => "failed",
        AgentStatus::Limited => "limited",
        AgentStatus::Archived => "archived",
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_owned();
    }
    let mut out: String = trimmed.chars().take(max_chars).collect();
    out.push('…');
    out
}

fn collect_entries(entries: &[AgentEntry], fallback_ms: f64, out: &mut Vec<ContextEntryInput>) {
    let mut last_ts = fallback_ms;
    for entry in entries {
        match entry {
            AgentEntry::User { text, attachments, sent_ms, .. } => {
                if let Some(ts) = sent_ms.filter(|t| t.is_finite() && *t > 0.0) {
                    last_ts = ts;
                }
                let mut combined = text.trim().to_owned();
                if !attachments.is_empty() {
                    if !combined.is_empty() {
                        combined.push('\n');
                    }
                    combined.push_str("Files: ");
                    combined.push_str(&attachments.join(", "));
                }
                if !combined.is_empty() {
                    out.push(ContextEntryInput { role: "user".to_owned(), text: combined, recorded_ms: last_ts });
                }
            }
            AgentEntry::Agent { text } => {
                let cleaned = text.trim();
                if !cleaned.is_empty() {
                    out.push(ContextEntryInput {
                        role: "assistant".to_owned(),
                        text: cleaned.to_owned(),
                        recorded_ms: last_ts,
                    });
                }
            }
            AgentEntry::Thought { text, started_ms } => {
                if let Some(ts) = started_ms.filter(|t| t.is_finite() && *t > 0.0) {
                    last_ts = ts;
                }
                let cleaned = truncate_chars(text, MAX_THOUGHT_CHARS);
                push_compact_entry(out, "thought", cleaned, last_ts);
            }
            AgentEntry::Tool { title, command, output, started_ms, ended_ms, .. } => {
                if let Some(ts) = ended_ms.or(*started_ms).filter(|t| t.is_finite() && *t > 0.0) {
                    last_ts = ts;
                }
                let mut parts = Vec::new();
                if !title.trim().is_empty() {
                    parts.push(title.trim().to_owned());
                }
                if let Some(cmd) = command.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    parts.push(cmd.to_owned());
                }
                if let Some(body) = output.as_deref().map(|s| truncate_chars(s, MAX_TOOL_OUTPUT_CHARS))
                    && !body.is_empty()
                {
                    parts.push(body);
                }
                if !parts.is_empty() {
                    push_compact_entry(out, "tool", parts.join("\n"), last_ts);
                }
            }
            AgentEntry::Subagent { title, prompt, reply, started_ms, ended_ms, .. } => {
                let start_ts = if started_ms.is_finite() && *started_ms > 0.0 { *started_ms } else { last_ts };
                let end_ts = ended_ms.filter(|t| t.is_finite() && *t > 0.0).unwrap_or(start_ts);
                last_ts = end_ts;
                if let Some(p) = prompt.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    let text = match title.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                        Some(t) => format!("[{t}] {p}"),
                        None => p.to_owned(),
                    };
                    out.push(ContextEntryInput { role: "user".to_owned(), text, recorded_ms: start_ts });
                }
                if let Some(r) = reply.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    out.push(ContextEntryInput {
                        role: "assistant".to_owned(),
                        text: r.to_owned(),
                        recorded_ms: end_ts,
                    });
                }
            }
            AgentEntry::Message { incoming, text } => {
                let cleaned = text.trim();
                if !cleaned.is_empty() {
                    out.push(ContextEntryInput {
                        role: if *incoming { "user" } else { "assistant" }.to_owned(),
                        text: cleaned.to_owned(),
                        recorded_ms: last_ts,
                    });
                }
            }
            AgentEntry::Question { title, chosen, .. } => {
                let mut parts = Vec::new();
                if !title.trim().is_empty() {
                    parts.push(title.trim().to_owned());
                }
                if let Some(ans) = chosen.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    parts.push(format!("Answer: {ans}"));
                }
                if !parts.is_empty() {
                    out.push(ContextEntryInput {
                        role: "user".to_owned(),
                        text: parts.join("\n"),
                        recorded_ms: last_ts,
                    });
                }
            }
            AgentEntry::Error { message } => {
                let cleaned = message.trim();
                if !cleaned.is_empty() {
                    out.push(ContextEntryInput {
                        role: "assistant".to_owned(),
                        text: format!("Error: {cleaned}"),
                        recorded_ms: last_ts,
                    });
                }
            }
            AgentEntry::Plan { .. } | AgentEntry::Permission { .. } => {}
        }
    }
}

/// Builds a [`SessionContextInput`] snapshot for indexing, or returns `None` when the task
/// should not be indexed (archived, ephemeral, or unreadable history).
pub(crate) fn extract_session_context(project_root: &Path, state: &TaskState) -> Option<SessionContextInput> {
    if state.ephemeral || state.task.status == AgentStatus::Archived || state.history.unreadable {
        return None;
    }
    let root = dunce::canonicalize(project_root).unwrap_or_else(|_| project_root.to_path_buf());
    let project_key = ide_store::project_key(&root);
    let project_name = root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| root.to_string_lossy().into_owned());
    let project_root_str = root.to_string_lossy().into_owned();

    let fallback_ms = if state.task.updated_ms.is_finite() && state.task.updated_ms > 0.0 {
        state.task.updated_ms
    } else {
        state.task.created_ms
    };
    let mut entries = Vec::new();
    collect_entries(&state.history.conversation.main.entries, fallback_ms, &mut entries);
    for sub in state.history.conversation.saved_subagents() {
        collect_entries(&sub.entries, fallback_ms, &mut entries);
    }

    Some(SessionContextInput {
        project_key,
        project_name,
        project_root: project_root_str,
        task_id: state.task.id.clone(),
        provider: state.task.provider.clone(),
        title: state.task.title.clone(),
        model: state.task.model.clone(),
        status: status_label(state.task.status).to_owned(),
        created_ms: state.task.created_ms,
        updated_ms: state.task.updated_ms,
        entries,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AgentToolStatus, Isolation};
    use ide_core::IpcPath;

    #[test]
    fn collects_user_input_assistant_output_and_tool_entries() {
        let entries = vec![
            AgentEntry::User {
                text: "Implement DuckDB vector search".into(),
                attachments: vec!["agent_context.rs".into()],
                images: vec![],
                sent_ms: Some(1_000.0),
                done_ms: Some(1_500.0),
                steered: false,
                recovery: None,
                retry_attempt: None,
            },
            AgentEntry::Agent { text: "Vectorized chunks stored in DuckDB.".into() },
            AgentEntry::Tool {
                id: "t1".into(),
                title: "Run tests".into(),
                kind: "execute".into(),
                status: AgentToolStatus::Completed,
                locations: vec![],
                images: vec![],
                output: Some("4 passed".into()),
                diffs: vec![],
                started_ms: Some(1_200.0),
                ended_ms: Some(1_400.0),
                command: Some("cargo test -p ide-store".into()),
                description: None,
            },
            AgentEntry::Error { message: "transient warning".into() },
        ];
        let mut out = Vec::new();
        collect_entries(&entries, 999.0, &mut out);
        assert_eq!(out.len(), 4);
        assert_eq!(out[0].role, "user");
        assert!(out[0].text.contains("agent_context.rs"));
        assert_eq!(out[1].role, "assistant");
        assert_eq!(out[2].role, "tool");
        assert!(out[2].text.contains("cargo test -p ide-store"));
        assert_eq!(out[3].role, "assistant");
        assert!(out[3].text.contains("transient warning"));
        let _ = (Isolation::Local, IpcPath::from(std::path::PathBuf::from("/")));
    }

    #[test]
    fn coalesces_consecutive_tool_and_thought_entries_into_compact_chunks() {
        let mut entries = vec![AgentEntry::User {
            text: "修复建筑一层地面物理支撑".into(),
            attachments: vec![],
            images: vec![],
            sent_ms: Some(1_000.0),
            done_ms: None,
            steered: false,
            recovery: None,
            retry_attempt: None,
        }];
        for i in 0..10 {
            entries.push(AgentEntry::Tool {
                id: format!("t-{i}"),
                title: format!("Read file {i}"),
                kind: "read".into(),
                status: AgentToolStatus::Completed,
                locations: vec![],
                images: vec![],
                output: Some(format!("result {i}")),
                diffs: vec![],
                started_ms: Some(1_010.0 + i as f64),
                ended_ms: Some(1_020.0 + i as f64),
                command: None,
                description: None,
            });
        }
        entries.push(AgentEntry::Thought { text: "Checking floor height".into(), started_ms: Some(1_100.0) });
        entries.push(AgentEntry::Thought { text: "Updating supportHeight".into(), started_ms: Some(1_110.0) });
        entries.push(AgentEntry::Agent { text: "已完成建筑一层地面物理支撑修复。".into() });

        let mut out = Vec::new();
        collect_entries(&entries, 999.0, &mut out);
        // 1 user + 1 merged tool group + 1 merged thought group + 1 assistant = 4 entries (down from 14).
        assert_eq!(out.len(), 4);
        assert_eq!(out[0].role, "user");
        assert_eq!(out[1].role, "tool");
        assert!(out[1].text.contains("Read file 0"));
        assert!(out[1].text.contains("Read file 9"));
        assert_eq!(out[2].role, "thought");
        assert!(out[2].text.contains("Checking floor height"));
        assert!(out[2].text.contains("Updating supportHeight"));
        assert_eq!(out[3].role, "assistant");
        assert!(out[3].text.contains("地面物理支撑"));
    }
}
