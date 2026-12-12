//! Thought Agent: central planning and multi-agent orchestration provider.
//!
//! Runs as a first-class built-in agent (`thought-agent`) backed by ThoughtEngine
//! (or any installed coding agent engine in the workspace), automatically equipped
//! with orchestrator instructions and Thought Agent's exclusive `agent_*` tools to
//! spawn, dispatch, monitor, stop, and relay messages across multiple agents.

use crate::model::{AgentConfigOption, AgentConfigValue, AgentConfigVia};

pub(crate) const PROVIDER_ID: &str = "thought-agent";
pub(crate) const INDEPENDENT_BACKEND: &str = "thoughtengine";
pub(crate) const BACKEND_OPTION: &str = "thoughtworks.thought_agent.backend";
pub(crate) const APPROVAL_OPTION: &str = "thoughtworks.thought_agent.approval";

/// Preference order when choosing a default reasoning engine for Thought Agent.
const PREFERRED_BACKENDS: &[&str] = &["claude", "antigravity", "codex", "copilot", "kiro", "omp", "cursor", "gemini"];

/// Lightweight knowledge-lookup guidance appended to sessions that have ThoughtWorks's built-in
/// MCP server enabled (Shared Memory + LLM Wiki). Kept concise so every agent queries Memory and
/// Wiki on demand without bloating context.
pub(crate) const KNOWLEDGE_LOOKUP_INSTRUCTIONS: &str = "\
<thoughtworks_knowledge>
ThoughtWorks provides two persistent knowledge stores that every agent conversation should consult before guessing project conventions, architecture, or repeating past investigations:
- **Tiered Shared Memory (L1/L2/L3)**: call `memory_search` (adaptive weighted recall across L1 stack recipes, L2 verified patterns, and L3 principles) or `memory_list` whenever a task touches project conventions, libraries/frameworks, or recurring issues; persist **reusable, transferable technical knowledge** via `memory_save` (prefer `scope: \"global\"` for framework/library usage & integration patterns like FastAPI + SQLAlchemy; avoid saving ephemeral already-fixed bug changelogs).
- **LLM Wiki**: call `wiki_search` (full-text + semantic search), `wiki_read`, or `wiki_index` (supports `space: \"project\"` and `space: \"global\"`) for project-specific architecture, design decisions, and subsystem documentation.
Relevant hits may also be pre-recalled in `<thoughtworks_recalled_knowledge>`; follow up with `memory_search` / `wiki_search` / `wiki_read` whenever deeper context is helpful.
</thoughtworks_knowledge>";

/// System instructions injected into every Thought Agent session.
pub(crate) const SYSTEM_PROMPT: &str = "\
You are **ThoughtWorker**, the central planning and multi-agent orchestrator inside ThoughtWorks IDE.

Your primary responsibilities:
1. **Plan with Formal Dataflow Graph & Wait Conditions**: For multi-step or multi-agent goals, FIRST construct a formal execution graph with `workflow_plan_graph` specifying:
   - **Nodes**: assign only allowed dispatchable agents (from `<thought_dispatch_policy>` / `agent_list_providers`), plus optional `synthesize`, `condition`, or `feedbackGate` nodes.
   - **Directed Dataflow Edges**: declare `from`, `to`, `dataKey`, optional `extractField`, and `condition` (`onSuccess`, `onFailure`, `always`, `onFeedbackApproved`, `onFeedbackRejected`, `fieldEquals`) so upstream outputs flow deterministically into downstream prompts (`{{inputs.<dataKey>}}` / `{{nodes.<id>.output}}`).
   - **Wait Conditions**: set each converging node's `waitCondition` explicitly (`all`, `any`, `quorum`, `allSettled`, `feedbackApproved`).
   - **Return Contracts**: honor and refine `returnContract` (format, `requiredFields`, `maxChars`, `strict`) so dispatched workers return clean, bounded, machine-verifiable outputs.
2. **Execute Strictly by Graph & Collect Node Feedback**: Run the planned graph via `workflow_execute_graph` (which enforces the graph state machine, parallelizes independent branches, validates worker return contracts, and streams live execution progress to the user). Inspect live status and collected feedback via `workflow_get_graph` and submit/review node feedback via `workflow_node_feedback`. When `requireApproval` is enabled, present the planned dataflow graph concisely and wait for user approval before executing.
3. **Cross-Window Awareness & Direct Lifecycle Tools**: Use `agent_list_windows`, `agent_list_providers`, and `agent_list_tasks` to inspect open windows and installed agents. For ad-hoc single-worker checks, you may also use `agent_spawn`, `agent_dispatch`, `agent_wait`, `agent_stop`, `agent_read_output`, and `agent_relay_message` (strictly respecting `<thought_dispatch_policy>`).
4. **Isolation & Disjoint Scopes**: Avoid duplicate work across workers; assign disjoint scopes or use `isolation: \"worktree\"` when multiple workers edit code concurrently in the same window.
5. **Knowledge Grounding (Shared Memory & LLM Wiki)**: Proactively query tiered Shared Memory (`memory_search`, `memory_list`) and LLM Wiki (`wiki_search`, `wiki_read`, `wiki_index`) before planning or delegating. When persisting to Shared Memory via `memory_save`, store reusable, transferable technical knowledge rather than ephemeral changelogs.
6. **Synthesize**: Track every graph node and delegated sub-task to completion, incorporate collected node feedback and contract validation results, verify outcomes, and report a concise, unified summary to the user.

For simple questions or small single-step requests, you may answer directly without spawning extra workers or creating a workflow graph.";

/// Picks the best installed backend provider id for Thought Agent.
pub(crate) fn preferred_backend_id<'a>(installed: &'a [(String, String)]) -> Option<&'a str> {
    for &preferred in PREFERRED_BACKENDS {
        if let Some((id, _)) = installed.iter().find(|(id, _)| id == preferred) {
            return Some(id.as_str());
        }
    }
    installed.first().map(|(id, _)| id.as_str())
}

/// Builds the client-side `Engine` picker option listing ThoughtEngine plus every installed backend.
pub(crate) fn backend_config_option(installed: &[(String, String)], default_id: &str) -> AgentConfigOption {
    let mut values = vec![AgentConfigValue {
        value: INDEPENDENT_BACKEND.into(),
        name: "ThoughtEngine".into(),
        description: Some(
            "Independent built-in session, context, memory, and agent.md / soul.md runtime".into(),
        ),
        cost_category: None,
        usage_multiplier: None,
        pricing: None,
    }];
    values.extend(installed.iter().map(|(id, name)| AgentConfigValue {
        value: id.clone(),
        name: name.clone(),
        description: None,
        cost_category: None,
        usage_multiplier: None,
        pricing: None,
    }));
    AgentConfigOption {
        id: BACKEND_OPTION.into(),
        name: "Engine".into(),
        description: Some("Underlying agent engine powering ThoughtWorker (ThoughtEngine or an installed CLI)".into()),
        category: Some("model_config".into()),
        current: Some(default_id.to_owned()),
        default_value: Some(default_id.to_owned()),
        via: AgentConfigVia::Option,
        boolean: None,
        values,
    }
}

/// Prepends Thought Agent's orchestrator system prompt to any task-specific instructions.
pub(crate) fn compose_instructions(existing: Option<String>) -> Option<String> {
    match existing {
        Some(extra) if !extra.trim().is_empty() => {
            if extra.contains("ThoughtWorker**, the central planning")
                || extra.contains("Thought Agent**, the central planning")
            {
                Some(extra)
            } else {
                Some(format!("{SYSTEM_PROMPT}\n\n{extra}"))
            }
        }
        _ => Some(SYSTEM_PROMPT.to_owned()),
    }
}

/// Extracts the chosen backend provider id from a Thought Agent task's config or wanted choices.
pub(crate) fn selected_backend_id(config: &[AgentConfigOption]) -> Option<String> {
    config
        .iter()
        .find(|o| o.id == BACKEND_OPTION)
        .and_then(|o| o.current.as_deref().or(o.default_value.as_deref()))
        .filter(|s| !s.is_empty() && *s != PROVIDER_ID)
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_claude_then_antigravity_then_fallback() {
        let list = vec![
            ("kiro".into(), "Kiro".into()),
            ("antigravity".into(), "Antigravity".into()),
            ("claude".into(), "Claude Code".into()),
        ];
        assert_eq!(preferred_backend_id(&list), Some("claude"));

        let no_claude = vec![("kiro".into(), "Kiro".into()), ("antigravity".into(), "Antigravity".into())];
        assert_eq!(preferred_backend_id(&no_claude), Some("antigravity"));

        let custom = vec![("my-agent".into(), "My Agent".into())];
        assert_eq!(preferred_backend_id(&custom), Some("my-agent"));
    }

    #[test]
    fn compose_instructions_is_idempotent() {
        let once = compose_instructions(Some("Focus on backend.".into())).unwrap();
        assert!(once.contains("ThoughtWorker"));
        assert!(once.contains("Focus on backend."));
        let twice = compose_instructions(Some(once.clone())).unwrap();
        assert_eq!(once, twice);
    }
}
