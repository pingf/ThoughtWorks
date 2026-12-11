//! ThoughtWorker dispatch policy, return contracts, and graph-based workflow state machine.
//!
//! Provides:
//! 1. [`ThoughtDispatchPolicy`] & [`AgentReturnContract`] — per-session allowlist of dispatchable
//!    agents and enforceable output format / field / length constraints.
//! 2. [`WorkflowGraph`] — formal execution dataflow graph with nodes, directed dataflow edges,
//!    explicit [`WaitCondition`] join semantics (`All`, `Any`, `Quorum`, `AllSettled`,
//!    `FeedbackApproved`), return validation, and per-node feedback collection.
//! 3. [`WorkflowManager`] — deterministic graph state machine driving parallel cross-window
//!    execution via [`crate::AgentDispatcher`], live `AgentEvent::WorkflowGraph` streaming,
//!    human/programmatic node feedback loops, and persistence.

use crate::dispatcher::AgentDispatcher;
use crate::model::{AgentConfigChoice, AgentEvent, AgentPrompt, AgentStatus, Isolation, NewAgentTask};
use ide_core::{CancellationToken, IdeError, IdeResult};
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use specta::Type;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::Notify;

const MAX_GRAPH_EVENTS: usize = 200;
const MAX_RAW_OUTPUT_CHARS: usize = 24_000;
const MAX_PAYLOAD_PREVIEW_CHARS: usize = 240;

fn default_true() -> bool {
    true
}

fn is_false(b: &bool) -> bool {
    !*b
}

fn now_ms() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64() * 1000.0).unwrap_or(0.0)
}

fn truncate_chars(text: &str, max_chars: usize) -> (String, bool) {
    if text.chars().count() <= max_chars {
        return (text.to_owned(), false);
    }
    let prefix: String = text.chars().take(max_chars).collect();
    (format!("{prefix}…"), true)
}

// ---------------------------------------------------------------------------
// Dispatch Policy & Return Contract
// ---------------------------------------------------------------------------

/// Expected return format enforced on dispatched worker agents.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum ReturnFormat {
    #[default]
    Freeform,
    Json,
    MarkdownSections,
    SummaryOnly,
}

/// Output constraint applied to a dispatched agent or workflow node.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AgentReturnContract {
    #[serde(default)]
    pub format: ReturnFormat,
    /// Required JSON keys (for `Json`) or markdown section headings (for `MarkdownSections`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_fields: Vec<String>,
    /// Optional JSON schema or structured contract specification.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    /// Optional maximum character budget enforced on collected output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_chars: Option<u32>,
    /// Free-text return constraint instructions appended to the worker's prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    /// When true, contract validation failures trigger retry (up to `max_retries`) or pause for feedback.
    #[serde(default, skip_serializing_if = "is_false")]
    pub strict: bool,
}

impl AgentReturnContract {
    pub fn is_empty(&self) -> bool {
        self.format == ReturnFormat::Freeform
            && self.required_fields.is_empty()
            && self.schema.as_deref().is_none_or(|s| s.trim().is_empty())
            && self.max_chars.is_none()
            && self.instructions.as_deref().is_none_or(|s| s.trim().is_empty())
            && !self.strict
    }

    /// Cleans whitespace and empty entries before persisting.
    pub fn normalized(&self) -> Self {
        let required_fields = self
            .required_fields
            .iter()
            .map(|f| f.trim().to_owned())
            .filter(|f| !f.is_empty())
            .collect();
        let schema = self.schema.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
        let instructions =
            self.instructions.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
        let max_chars = self.max_chars.filter(|&n| n > 0);
        Self { format: self.format, required_fields, schema, max_chars, instructions, strict: self.strict }
    }

    /// Renders machine- and human-readable return constraint instructions for a dispatched worker.
    pub fn render_prompt_instructions(&self) -> String {
        if self.is_empty() {
            return String::new();
        }
        let mut lines = vec!["<return_contract>".to_owned()];
        lines.push("You MUST follow this exact return contract for your final response:".to_owned());
        match self.format {
            ReturnFormat::Freeform => {}
            ReturnFormat::Json => {
                lines.push("- Format: Return a valid JSON object (wrapped in a ```json fenced block or raw JSON).".to_owned());
            }
            ReturnFormat::MarkdownSections => {
                lines.push("- Format: Structure your final answer using Markdown `## <Section>` headings.".to_owned());
            }
            ReturnFormat::SummaryOnly => {
                lines.push("- Format: Return ONLY a concise executive summary (no verbose logs or preamble).".to_owned());
            }
        }
        if !self.required_fields.is_empty() {
            let label = match self.format {
                ReturnFormat::MarkdownSections => "Required headings",
                _ => "Required fields",
            };
            lines.push(format!("- {label}: {}", self.required_fields.join(", ")));
        }
        if let Some(max) = self.max_chars {
            lines.push(format!("- Maximum length: {max} characters."));
        }
        if let Some(schema) = self.schema.as_deref().filter(|s| !s.trim().is_empty()) {
            lines.push(format!("- Schema:\n```json\n{}\n```", schema.trim()));
        }
        if let Some(extra) = self.instructions.as_deref().filter(|s| !s.trim().is_empty()) {
            lines.push(format!("- Additional constraints: {}", extra.trim()));
        }
        if self.strict {
            lines.push("- Strict mode is enabled: responses missing required fields or invalid format will be rejected.".to_owned());
        }
        lines.push("</return_contract>".to_owned());
        lines.join("\n")
    }

    /// Validates a worker's raw reply against this contract and returns `(effective_output, validation)`.
    pub fn validate_and_apply(&self, raw: &str) -> (String, ReturnValidationResult) {
        let trimmed = raw.trim();
        let mut warnings = Vec::new();
        let mut missing_fields = Vec::new();
        let mut extracted_json: Option<String> = None;
        let mut valid = true;

        match self.format {
            ReturnFormat::Json => match extract_json_value(trimmed) {
                Some(val) => {
                    if let Some(obj) = val.as_object() {
                        for field in &self.required_fields {
                            if !json_has_path(obj, field) {
                                missing_fields.push(field.clone());
                            }
                        }
                    } else if !self.required_fields.is_empty() {
                        valid = false;
                        warnings.push("Expected a JSON object containing required fields".to_owned());
                        missing_fields.extend(self.required_fields.iter().cloned());
                    }
                    if !missing_fields.is_empty() {
                        valid = false;
                        warnings.push(format!("Missing required JSON field(s): {}", missing_fields.join(", ")));
                    }
                    extracted_json = serde_json::to_string_pretty(&val).ok();
                }
                None => {
                    valid = false;
                    warnings.push("Expected valid JSON output, but no JSON object could be parsed".to_owned());
                    missing_fields.extend(self.required_fields.iter().cloned());
                }
            },
            ReturnFormat::MarkdownSections => {
                let headings = extract_markdown_headings(trimmed);
                for field in &self.required_fields {
                    let needle = field.trim().to_ascii_lowercase();
                    if !headings.iter().any(|h| h == &needle || h.contains(&needle)) {
                        missing_fields.push(field.clone());
                    }
                }
                if !missing_fields.is_empty() {
                    valid = false;
                    warnings.push(format!("Missing required Markdown section(s): {}", missing_fields.join(", ")));
                }
            }
            ReturnFormat::SummaryOnly | ReturnFormat::Freeform => {
                if !self.required_fields.is_empty() {
                    let lower = trimmed.to_ascii_lowercase();
                    for field in &self.required_fields {
                        if !lower.contains(&field.to_ascii_lowercase()) {
                            missing_fields.push(field.clone());
                        }
                    }
                    if !missing_fields.is_empty() {
                        valid = false;
                        warnings.push(format!("Missing required item(s): {}", missing_fields.join(", ")));
                    }
                }
            }
        }

        let base_output = extracted_json.as_deref().unwrap_or(trimmed);
        let (effective, truncated) = match self.max_chars {
            Some(limit) if limit > 0 => {
                let (out, was_truncated) = truncate_chars(base_output, limit as usize);
                if was_truncated {
                    warnings.push(format!("Output exceeded {limit} chars and was truncated"));
                }
                (out, was_truncated)
            }
            _ => (base_output.to_owned(), false),
        };

        (
            effective,
            ReturnValidationResult {
                valid,
                format: self.format,
                missing_fields,
                truncated,
                warnings,
                extracted_json,
            },
        )
    }
}

/// Per-agent rule inside [`ThoughtDispatchPolicy`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct DispatchableAgentRule {
    pub provider_id: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolation: Option<Isolation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub return_contract: Option<AgentReturnContract>,
}

/// Per-session dispatchable agents & return contract policy for ThoughtWorker.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ThoughtDispatchPolicy {
    /// Explicit per-provider allowlist and per-agent overrides. When empty, all installed non-thought-agent providers are allowed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<DispatchableAgentRule>,
    /// Default return contract enforced on dispatched agents unless overridden per agent or per graph node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_return_contract: Option<AgentReturnContract>,
    /// When true, planned execution graphs pause in `Planned` state for explicit user approval before running.
    #[serde(default, skip_serializing_if = "is_false")]
    pub require_plan_approval: bool,
}

impl ThoughtDispatchPolicy {
    pub fn is_empty(&self) -> bool {
        self.agents.is_empty()
            && self.default_return_contract.as_ref().is_none_or(AgentReturnContract::is_empty)
            && !self.require_plan_approval
    }

    pub fn normalized(&self) -> Self {
        let mut seen = HashSet::new();
        let mut agents = Vec::new();
        for rule in &self.agents {
            let pid = rule.provider_id.trim();
            if pid.is_empty() || pid == crate::thought_agent::PROVIDER_ID || !seen.insert(pid.to_owned()) {
                continue;
            }
            let return_contract = rule
                .return_contract
                .as_ref()
                .map(AgentReturnContract::normalized)
                .filter(|c| !c.is_empty());
            agents.push(DispatchableAgentRule {
                provider_id: pid.to_owned(),
                enabled: rule.enabled,
                model: rule.model.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned),
                isolation: rule.isolation,
                role_hint: rule.role_hint.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned),
                return_contract,
            });
        }
        let default_return_contract = self
            .default_return_contract
            .as_ref()
            .map(AgentReturnContract::normalized)
            .filter(|c| !c.is_empty());
        Self { agents, default_return_contract, require_plan_approval: self.require_plan_approval }
    }

    /// Returns true if `provider_id` is allowed to be dispatched under this policy.
    pub fn is_provider_allowed(&self, provider_id: &str) -> bool {
        if provider_id == crate::thought_agent::PROVIDER_ID {
            return false;
        }
        if self.agents.is_empty() {
            return true;
        }
        self.agents.iter().find(|r| r.provider_id == provider_id).is_some_and(|r| r.enabled)
    }

    pub fn rule_for(&self, provider_id: &str) -> Option<&DispatchableAgentRule> {
        self.agents.iter().find(|r| r.provider_id == provider_id)
    }

    /// Resolves the effective return contract with precedence: node override > per-agent override > policy default.
    pub fn effective_contract(
        &self,
        provider_id: Option<&str>,
        node_override: Option<&AgentReturnContract>,
    ) -> Option<AgentReturnContract> {
        if let Some(c) = node_override.filter(|c| !c.is_empty()) {
            return Some(c.normalized());
        }
        if let Some(pid) = provider_id
            && let Some(rule) = self.rule_for(pid)
            && let Some(c) = rule.return_contract.as_ref().filter(|c| !c.is_empty())
        {
            return Some(c.normalized());
        }
        self.default_return_contract.as_ref().filter(|c| !c.is_empty()).map(AgentReturnContract::normalized)
    }

    /// Renders a concise `<thought_dispatch_policy>` block for ThoughtWorker's system/turn prompt.
    pub fn render_prompt_section(&self, installed_providers: &[(String, String)]) -> String {
        if self.is_empty() {
            return String::new();
        }
        let mut out = String::from("\n\n<thought_dispatch_policy>\n");
        let allowed: Vec<String> = if self.agents.is_empty() {
            installed_providers
                .iter()
                .filter(|(id, _)| id != crate::thought_agent::PROVIDER_ID)
                .map(|(id, name)| format!("`{id}` ({name})"))
                .collect()
        } else {
            self.agents
                .iter()
                .filter(|r| r.enabled)
                .map(|r| {
                    let mut desc = format!("`{}`", r.provider_id);
                    if let Some((_, name)) = installed_providers.iter().find(|(id, _)| id == &r.provider_id) {
                        desc.push_str(&format!(" ({name})"));
                    }
                    if let Some(role) = r.role_hint.as_deref() {
                        desc.push_str(&format!(" — role: {role}"));
                    }
                    if let Some(model) = r.model.as_deref() {
                        desc.push_str(&format!(" [model: {model}]"));
                    }
                    if let Some(iso) = r.isolation {
                        desc.push_str(&format!(" [isolation: {iso:?}]"));
                    }
                    if let Some(c) = r.return_contract.as_ref().filter(|c| !c.is_empty()) {
                        desc.push_str(&format!(" [return: {:?}]", c.format));
                    }
                    desc
                })
                .collect()
        };
        if allowed.is_empty() {
            out.push_str(
                "Allowed dispatchable agents: NONE (do not spawn worker agents; handle directly or ask user to enable agents).\n",
            );
        } else {
            out.push_str(&format!("Allowed dispatchable agents (STRICTLY ENFORCED): {}\n", allowed.join(", ")));
        }
        if let Some(c) = self.default_return_contract.as_ref().filter(|c| !c.is_empty()) {
            out.push_str(&format!(
                "Default worker return contract: format={:?}, requiredFields=[{}], maxChars={:?}, strict={}.\n",
                c.format,
                c.required_fields.join(", "),
                c.max_chars,
                c.strict
            ));
        }
        if self.require_plan_approval {
            out.push_str(
                "Plan approval required: true — call `workflow_plan_graph` first and wait for user approval before executing nodes.\n",
            );
        }
        out.push_str("</thought_dispatch_policy>");
        out
    }
}

// ---------------------------------------------------------------------------
// Workflow Graph State Machine Models
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum WorkflowGraphStatus {
    #[default]
    Planned,
    Running,
    Paused,
    WaitingFeedback,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum WorkflowNodeKind {
    #[default]
    Agent,
    Synthesize,
    FeedbackGate,
    Condition,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum WorkflowNodeStatus {
    #[default]
    Pending,
    Waiting,
    Ready,
    Running,
    WaitingFeedback,
    Completed,
    Failed,
    Skipped,
    Cancelled,
}

impl WorkflowNodeStatus {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Skipped | Self::Cancelled)
    }
}

/// Join / wait condition governing when a node transitions from `Waiting` to `Ready`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum WaitCondition {
    /// Wait for every incoming non-feedback edge to be satisfied (barrier join).
    #[default]
    All,
    /// Proceed as soon as any single incoming edge is satisfied (race / first-wins).
    Any,
    /// Wait until at least `count` incoming edges are satisfied.
    Quorum { count: u32 },
    /// Wait until all incoming source nodes reach any terminal state (completed, failed, skipped, cancelled).
    AllSettled,
    /// Wait for upstream edges to be satisfied AND explicit approval feedback on this node.
    FeedbackApproved,
}

/// Routing condition evaluated on an edge `from -> to` once `from` produces a result or feedback.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum EdgeCondition {
    #[default]
    OnSuccess,
    OnFailure,
    Always,
    OnFeedbackApproved,
    OnFeedbackRejected,
    FieldEquals {
        field: String,
        value: String,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum EdgeFlowState {
    #[default]
    Idle,
    Satisfied,
    Active,
    Transferred,
    NotTaken,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum FeedbackSource {
    #[default]
    User,
    Orchestrator,
    Worker,
    System,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum FeedbackKind {
    #[default]
    Comment,
    Approve,
    RequestRevision,
    Reject,
    Warning,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum WorkflowControlAction {
    Approve,
    Execute,
    Pause,
    Resume,
    Cancel,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct NodeFeedback {
    pub id: String,
    pub node_id: String,
    pub source: FeedbackSource,
    pub author: String,
    pub kind: FeedbackKind,
    pub message: String,
    pub created_ms: f64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ReturnValidationResult {
    pub valid: bool,
    pub format: ReturnFormat,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_fields: Vec<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extracted_json: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowTransitionEvent {
    pub id: String,
    pub at_ms: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
    pub from_state: String,
    pub to_state: String,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowEdge {
    pub id: String,
    pub from: String,
    pub to: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extract_field: Option<String>,
    #[serde(default)]
    pub condition: EdgeCondition,
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_feedback_edge: bool,
    #[serde(default)]
    pub state: EdgeFlowState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_payload_preview: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowNode {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub kind: WorkflowNodeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default)]
    pub isolation: Isolation,
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub wait_condition: WaitCondition,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub return_contract: Option<AgentReturnContract>,
    #[serde(default)]
    pub max_retries: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u32>,
    // Runtime state
    #[serde(default)]
    pub status: WorkflowNodeStatus,
    #[serde(default)]
    pub attempt: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_window: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub input_payloads: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub return_validation: Option<ReturnValidationResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub feedback: Vec<NodeFeedback>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowGraph {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_window: Option<String>,
    pub title: String,
    pub goal: String,
    pub status: WorkflowGraphStatus,
    #[serde(default, skip_serializing_if = "is_false")]
    pub require_approval: bool,
    pub nodes: Vec<WorkflowNode>,
    pub edges: Vec<WorkflowEdge>,
    pub created_ms: f64,
    pub updated_ms: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<WorkflowTransitionEvent>,
}

impl WorkflowGraph {
    pub fn record_event(
        &mut self,
        node_id: Option<String>,
        from_state: impl Into<String>,
        to_state: impl Into<String>,
        detail: impl Into<String>,
    ) {
        let at_ms = now_ms();
        self.updated_ms = at_ms;
        self.events.push(WorkflowTransitionEvent {
            id: format!("ev-{}", uuid::Uuid::new_v4().simple()),
            at_ms,
            node_id,
            from_state: from_state.into(),
            to_state: to_state.into(),
            detail: detail.into(),
        });
        if self.events.len() > MAX_GRAPH_EVENTS {
            let overflow = self.events.len() - MAX_GRAPH_EVENTS;
            self.events.drain(0..overflow);
        }
    }

    pub fn node(&self, id: &str) -> Option<&WorkflowNode> {
        self.nodes.iter().find(|n| n.id == id)
    }

    pub fn node_mut(&mut self, id: &str) -> Option<&mut WorkflowNode> {
        self.nodes.iter_mut().find(|n| n.id == id)
    }

    /// Aggregates all feedback collected across every node for final synthesis or UI reporting.
    pub fn feedback_summary(&self) -> Value {
        let mut by_node = Vec::new();
        let mut total_feedback = 0usize;
        let mut approvals = 0usize;
        let mut revisions = 0usize;
        let mut rejections = 0usize;
        let mut warnings = 0usize;
        for n in &self.nodes {
            if n.feedback.is_empty() && n.return_validation.as_ref().is_none_or(|v| v.valid) {
                continue;
            }
            for fb in &n.feedback {
                total_feedback += 1;
                match fb.kind {
                    FeedbackKind::Approve => approvals += 1,
                    FeedbackKind::RequestRevision => revisions += 1,
                    FeedbackKind::Reject => rejections += 1,
                    FeedbackKind::Warning => warnings += 1,
                    FeedbackKind::Comment => {}
                }
            }
            by_node.push(json!({
                "nodeId": n.id,
                "title": n.title,
                "status": n.status,
                "returnValid": n.return_validation.as_ref().map(|v| v.valid),
                "feedback": n.feedback,
            }));
        }
        json!({
            "graphId": self.id,
            "status": self.status,
            "totalFeedback": total_feedback,
            "approvals": approvals,
            "revisions": revisions,
            "rejections": rejections,
            "warnings": warnings,
            "nodes": by_node,
        })
    }
}

// ---------------------------------------------------------------------------
// Planning Input Specs (used by ThoughtEngine, MCP tools, and tests)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowNodeSpec {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub kind: WorkflowNodeKind,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub window: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub isolation: Option<Isolation>,
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub wait_condition: WaitCondition,
    #[serde(default)]
    pub return_contract: Option<AgentReturnContract>,
    #[serde(default)]
    pub max_retries: Option<u32>,
    #[serde(default)]
    pub timeout_secs: Option<u32>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowEdgeSpec {
    #[serde(default)]
    pub id: Option<String>,
    pub from: String,
    pub to: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub data_key: Option<String>,
    #[serde(default)]
    pub extract_field: Option<String>,
    #[serde(default)]
    pub condition: EdgeCondition,
    #[serde(default)]
    pub is_feedback_edge: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowPlanSpec {
    pub title: String,
    #[serde(default)]
    pub goal: String,
    #[serde(default)]
    pub require_approval: Option<bool>,
    pub nodes: Vec<WorkflowNodeSpec>,
    #[serde(default)]
    pub edges: Vec<WorkflowEdgeSpec>,
}

// ---------------------------------------------------------------------------
// Pure Graph Validation & State-Machine Evaluation
// ---------------------------------------------------------------------------

/// Validates a [`WorkflowPlanSpec`] against policy and DAG constraints, returning an initialized [`WorkflowGraph`].
pub fn build_and_validate_graph(
    spec: WorkflowPlanSpec,
    owner_task_id: Option<String>,
    owner_window: Option<String>,
    policy: Option<&ThoughtDispatchPolicy>,
) -> IdeResult<WorkflowGraph> {
    let title = spec.title.trim().to_owned();
    if title.is_empty() {
        return Err(IdeError::invalid("workflow graph `title` is required"));
    }
    if spec.nodes.is_empty() {
        return Err(IdeError::invalid("workflow graph must contain at least one node"));
    }

    let mut seen_nodes = HashSet::new();
    let mut nodes = Vec::with_capacity(spec.nodes.len());
    for n in spec.nodes {
        let id = n.id.trim().to_owned();
        if id.is_empty() {
            return Err(IdeError::invalid("every workflow node must have a non-empty `id`"));
        }
        if !seen_nodes.insert(id.clone()) {
            return Err(IdeError::invalid(format!("duplicate workflow node id `{id}`")));
        }
        let provider = n.provider.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
        if n.kind == WorkflowNodeKind::Agent {
            let pid = provider
                .as_deref()
                .ok_or_else(|| IdeError::invalid(format!("agent node `{id}` requires a `provider`")))?;
            if pid == crate::thought_agent::PROVIDER_ID {
                return Err(IdeError::invalid(format!(
                    "agent node `{id}` cannot recursively dispatch `{pid}`"
                )));
            }
            if let Some(pol) = policy
                && !pol.is_provider_allowed(pid)
            {
                return Err(IdeError::invalid(format!(
                    "agent `{pid}` on node `{id}` is not allowed by ThoughtWorker's Dispatchable Agents policy"
                )));
            }
        }
        let rule = provider.as_deref().and_then(|pid| policy.and_then(|p| p.rule_for(pid)));
        let model = n.model.filter(|s| !s.trim().is_empty()).or_else(|| rule.and_then(|r| r.model.clone()));
        let isolation = n.isolation.or_else(|| rule.and_then(|r| r.isolation)).unwrap_or(Isolation::Local);
        let return_contract = match policy {
            Some(pol) => pol.effective_contract(provider.as_deref(), n.return_contract.as_ref()),
            None => n.return_contract.map(|c| c.normalized()).filter(|c| !c.is_empty()),
        };

        nodes.push(WorkflowNode {
            id,
            title: if n.title.trim().is_empty() { n.id.clone() } else { n.title.trim().to_owned() },
            description: n.description.filter(|s| !s.trim().is_empty()),
            kind: n.kind,
            provider,
            window: n.window.filter(|s| !s.trim().is_empty()),
            model,
            isolation,
            prompt: n.prompt,
            wait_condition: n.wait_condition,
            return_contract,
            max_retries: n.max_retries.unwrap_or(1),
            timeout_secs: n.timeout_secs,
            status: WorkflowNodeStatus::Pending,
            attempt: 0,
            task_id: None,
            resolved_window: None,
            started_ms: None,
            ended_ms: None,
            input_payloads: BTreeMap::new(),
            output: None,
            return_validation: None,
            error: None,
            feedback: Vec::new(),
        });
    }

    let mut seen_edges = HashSet::new();
    let mut edges = Vec::with_capacity(spec.edges.len());
    for (idx, e) in spec.edges.into_iter().enumerate() {
        let from = e.from.trim().to_owned();
        let to = e.to.trim().to_owned();
        if !seen_nodes.contains(&from) {
            return Err(IdeError::invalid(format!("edge references unknown source node `{from}`")));
        }
        if !seen_nodes.contains(&to) {
            return Err(IdeError::invalid(format!("edge references unknown target node `{to}`")));
        }
        if from == to && !e.is_feedback_edge {
            return Err(IdeError::invalid(format!("self-loop on node `{from}` requires `isFeedbackEdge: true`")));
        }
        let eid = e
            .id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("e-{idx}-{from}-{to}"));
        if !seen_edges.insert(eid.clone()) {
            return Err(IdeError::invalid(format!("duplicate edge id `{eid}`")));
        }
        let is_feedback_edge =
            e.is_feedback_edge || matches!(e.condition, EdgeCondition::OnFeedbackRejected);
        edges.push(WorkflowEdge {
            id: eid,
            from,
            to,
            label: e.label.filter(|s| !s.trim().is_empty()),
            data_key: e.data_key.filter(|s| !s.trim().is_empty()),
            extract_field: e.extract_field.filter(|s| !s.trim().is_empty()),
            condition: e.condition,
            is_feedback_edge,
            state: EdgeFlowState::Idle,
            last_payload_preview: None,
        });
    }

    // Forward DAG acyclicity check (non-feedback edges must form a valid DAG).
    verify_forward_dag(&nodes, &edges)?;

    // Initialize root vs waiting node states.
    let has_incoming: HashSet<&str> =
        edges.iter().filter(|e| !e.is_feedback_edge).map(|e| e.to.as_str()).collect();
    for node in &mut nodes {
        node.status = if has_incoming.contains(node.id.as_str()) {
            WorkflowNodeStatus::Waiting
        } else {
            WorkflowNodeStatus::Ready
        };
    }

    let require_approval =
        spec.require_approval.unwrap_or_else(|| policy.is_some_and(|p| p.require_plan_approval));
    let created_ms = now_ms();
    let mut graph = WorkflowGraph {
        id: format!("wf-{}", &uuid::Uuid::new_v4().simple().to_string()[..12]),
        owner_task_id,
        owner_window,
        title,
        goal: spec.goal,
        status: WorkflowGraphStatus::Planned,
        require_approval,
        nodes,
        edges,
        created_ms,
        updated_ms: created_ms,
        started_ms: None,
        ended_ms: None,
        events: Vec::new(),
    };
    graph.record_event(
        None,
        "draft",
        "planned",
        format!("Planned dataflow graph with {} nodes and {} edges", graph.nodes.len(), graph.edges.len()),
    );
    Ok(graph)
}

fn verify_forward_dag(nodes: &[WorkflowNode], edges: &[WorkflowEdge]) -> IdeResult<()> {
    let mut indegree: HashMap<&str, usize> = nodes.iter().map(|n| (n.id.as_str(), 0)).collect();
    let mut adj: HashMap<&str, Vec<&str>> = HashMap::new();
    for e in edges.iter().filter(|e| !e.is_feedback_edge) {
        *indegree.entry(e.to.as_str()).or_insert(0) += 1;
        adj.entry(e.from.as_str()).or_default().push(e.to.as_str());
    }
    let mut queue: VecDeque<&str> = indegree
        .iter()
        .filter_map(|(&id, &deg)| (deg == 0).then_some(id))
        .collect();
    let mut visited = 0usize;
    while let Some(id) = queue.pop_front() {
        visited += 1;
        if let Some(nexts) = adj.get(id) {
            for &nxt in nexts {
                if let Some(deg) = indegree.get_mut(nxt) {
                    *deg -= 1;
                    if *deg == 0 {
                        queue.push_back(nxt);
                    }
                }
            }
        }
    }
    if visited != nodes.len() {
        return Err(IdeError::invalid(
            "workflow graph contains a cycle among non-feedback edges; mark rework loops with `isFeedbackEdge: true`",
        ));
    }
    Ok(())
}

/// Evaluates an edge condition against its source node's current state, output, and feedback.
fn evaluate_edge_condition(edge: &WorkflowEdge, src: &WorkflowNode) -> Option<bool> {
    match &edge.condition {
        EdgeCondition::OnSuccess => match src.status {
            WorkflowNodeStatus::Completed => Some(true),
            WorkflowNodeStatus::Failed | WorkflowNodeStatus::Skipped | WorkflowNodeStatus::Cancelled => Some(false),
            _ => None,
        },
        EdgeCondition::OnFailure => match src.status {
            WorkflowNodeStatus::Failed => Some(true),
            WorkflowNodeStatus::Completed | WorkflowNodeStatus::Skipped | WorkflowNodeStatus::Cancelled => Some(false),
            _ => None,
        },
        EdgeCondition::Always => {
            if src.status.is_terminal() {
                Some(true)
            } else {
                None
            }
        }
        EdgeCondition::OnFeedbackApproved => {
            if src.feedback.iter().rev().any(|f| f.kind == FeedbackKind::Approve) {
                Some(true)
            } else if src.status.is_terminal() {
                Some(false)
            } else {
                None
            }
        }
        EdgeCondition::OnFeedbackRejected => {
            if src.feedback.iter().rev().any(|f| matches!(f.kind, FeedbackKind::Reject | FeedbackKind::RequestRevision))
            {
                Some(true)
            } else if src.status == WorkflowNodeStatus::Completed {
                Some(false)
            } else {
                None
            }
        }
        EdgeCondition::FieldEquals { field, value } => {
            if src.status == WorkflowNodeStatus::Completed {
                let extracted = extract_node_field(src, field);
                Some(extracted.as_deref().is_some_and(|v| v.eq_ignore_ascii_case(value.trim())))
            } else if src.status.is_terminal() {
                Some(false)
            } else {
                None
            }
        }
    }
}

/// Deterministic state-machine tick: updates edge flow states and promotes eligible nodes to
/// `Ready`, `WaitingFeedback`, or `Skipped`. Returns all node IDs currently in `Ready`.
pub fn evaluate_graph_transitions(graph: &mut WorkflowGraph) -> Vec<String> {
    // 1. Update forward edge states based on source nodes.
    let src_snapshots: HashMap<String, WorkflowNode> =
        graph.nodes.iter().map(|n| (n.id.clone(), n.clone())).collect();
    for edge in &mut graph.edges {
        if edge.is_feedback_edge {
            continue;
        }
        if matches!(edge.state, EdgeFlowState::Active | EdgeFlowState::Transferred) {
            continue;
        }
        if let Some(src) = src_snapshots.get(&edge.from) {
            match evaluate_edge_condition(edge, src) {
                Some(true) => edge.state = EdgeFlowState::Satisfied,
                Some(false) => edge.state = EdgeFlowState::NotTaken,
                None => edge.state = EdgeFlowState::Idle,
            }
        }
    }

    // 2. Evaluate each Pending / Waiting node against its WaitCondition (fixed-point loop so Skipped propagates).
    loop {
        let mut progressed = false;
        let node_ids: Vec<String> = graph.nodes.iter().map(|n| n.id.clone()).collect();
        for node_id in node_ids {
            let Some(node_idx) = graph.nodes.iter().position(|n| n.id == node_id) else {
                continue;
            };
            let status = graph.nodes[node_idx].status;
            if !matches!(status, WorkflowNodeStatus::Pending | WorkflowNodeStatus::Waiting) {
                continue;
            }
            let incoming: Vec<WorkflowEdge> = graph
                .edges
                .iter()
                .filter(|e| !e.is_feedback_edge && e.to == node_id)
                .cloned()
                .collect();

            if incoming.is_empty() {
                let needs_approval = matches!(graph.nodes[node_idx].wait_condition, WaitCondition::FeedbackApproved);
                let approved = graph.nodes[node_idx].feedback.iter().any(|f| f.kind == FeedbackKind::Approve);
                let next = if needs_approval && !approved {
                    WorkflowNodeStatus::WaitingFeedback
                } else {
                    WorkflowNodeStatus::Ready
                };
                if next != status {
                    graph.nodes[node_idx].status = next;
                    graph.record_event(
                        Some(node_id),
                        format!("{status:?}"),
                        format!("{next:?}"),
                        "Root node ready",
                    );
                    progressed = true;
                }
                continue;
            }

            let total = incoming.len();
            let satisfied = incoming
                .iter()
                .filter(|e| matches!(e.state, EdgeFlowState::Satisfied | EdgeFlowState::Active | EdgeFlowState::Transferred))
                .count();
            let not_taken = incoming.iter().filter(|e| e.state == EdgeFlowState::NotTaken).count();
            let possible = total.saturating_sub(not_taken);
            let all_sources_terminal = incoming.iter().all(|e| {
                graph.nodes.iter().find(|n| n.id == e.from).is_some_and(|n| n.status.is_terminal())
            });

            let wait_cond = graph.nodes[node_idx].wait_condition.clone();
            let next_status = match wait_cond {
                WaitCondition::All => {
                    if satisfied == total {
                        Some(WorkflowNodeStatus::Ready)
                    } else if not_taken > 0 {
                        Some(WorkflowNodeStatus::Skipped)
                    } else {
                        None
                    }
                }
                WaitCondition::Any => {
                    if satisfied >= 1 {
                        Some(WorkflowNodeStatus::Ready)
                    } else if possible == 0 {
                        Some(WorkflowNodeStatus::Skipped)
                    } else {
                        None
                    }
                }
                WaitCondition::Quorum { count } => {
                    let needed = (count.max(1) as usize).min(total);
                    if satisfied >= needed {
                        Some(WorkflowNodeStatus::Ready)
                    } else if possible < needed {
                        Some(WorkflowNodeStatus::Skipped)
                    } else {
                        None
                    }
                }
                WaitCondition::AllSettled => {
                    if all_sources_terminal {
                        Some(WorkflowNodeStatus::Ready)
                    } else {
                        None
                    }
                }
                WaitCondition::FeedbackApproved => {
                    if satisfied == total {
                        if graph.nodes[node_idx].feedback.iter().any(|f| f.kind == FeedbackKind::Approve) {
                            Some(WorkflowNodeStatus::Ready)
                        } else {
                            Some(WorkflowNodeStatus::WaitingFeedback)
                        }
                    } else if not_taken > 0 {
                        Some(WorkflowNodeStatus::Skipped)
                    } else {
                        None
                    }
                }
            };

            if let Some(next) = next_status
                && next != status
            {
                graph.nodes[node_idx].status = next;
                let reason = match next {
                    WorkflowNodeStatus::Ready => format!("Wait condition satisfied ({satisfied}/{total})"),
                    WorkflowNodeStatus::Skipped => format!("Upstream condition not met ({not_taken}/{total} not taken)"),
                    WorkflowNodeStatus::WaitingFeedback => "Waiting for approval feedback".to_owned(),
                    _ => format!("Transitioned to {next:?}"),
                };
                graph.record_event(Some(node_id.clone()), format!("{status:?}"), format!("{next:?}"), reason);
                // Re-evaluate edges leaving this newly-skipped node so downstream skips cascade cleanly.
                if next == WorkflowNodeStatus::Skipped {
                    let skipped_snapshot = graph.nodes[node_idx].clone();
                    for edge in &mut graph.edges {
                        if !edge.is_feedback_edge && edge.from == node_id {
                            if let Some(res) = evaluate_edge_condition(edge, &skipped_snapshot) {
                                edge.state = if res { EdgeFlowState::Satisfied } else { EdgeFlowState::NotTaken };
                            }
                        }
                    }
                }
                progressed = true;
            }
        }
        if !progressed {
            break;
        }
    }

    graph
        .nodes
        .iter()
        .filter(|n| n.status == WorkflowNodeStatus::Ready)
        .map(|n| n.id.clone())
        .collect()
}

/// Resolves all incoming dataflow edge payloads for `node_id`, interpolates prompt placeholders,
/// marks edges `Transferred`, and returns `(resolved_prompt, input_payloads)`.
pub fn resolve_node_dataflow(graph: &mut WorkflowGraph, node_id: &str) -> (String, BTreeMap<String, String>) {
    let snapshots: HashMap<String, WorkflowNode> =
        graph.nodes.iter().map(|n| (n.id.clone(), n.clone())).collect();
    let mut payloads = BTreeMap::new();
    let mut template_vars: HashMap<String, String> = HashMap::new();

    for edge in &mut graph.edges {
        if edge.is_feedback_edge || edge.to != node_id {
            continue;
        }
        if !matches!(edge.state, EdgeFlowState::Satisfied | EdgeFlowState::Active | EdgeFlowState::Transferred) {
            continue;
        }
        let Some(src) = snapshots.get(&edge.from) else {
            continue;
        };
        let raw_val = if let Some(field) = edge.extract_field.as_deref() {
            extract_node_field(src, field)
                .or_else(|| src.output.clone())
                .unwrap_or_default()
        } else {
            src.output
                .clone()
                .or_else(|| src.error.as_ref().map(|e| format!("Error: {e}")))
                .unwrap_or_default()
        };
        let key = edge.data_key.clone().unwrap_or_else(|| edge.from.clone());
        let (preview, _) = truncate_chars(raw_val.trim(), MAX_PAYLOAD_PREVIEW_CHARS);
        edge.state = EdgeFlowState::Transferred;
        edge.last_payload_preview = Some(preview);

        template_vars.insert(format!("inputs.{key}"), raw_val.clone());
        template_vars.insert(format!("nodes.{}.output", edge.from), src.output.clone().unwrap_or_default());
        if let Some(field) = edge.extract_field.as_deref() {
            template_vars.insert(format!("nodes.{}.field.{field}", edge.from), raw_val.clone());
        }
        payloads.insert(key, raw_val);
    }

    let Some(node) = graph.node_mut(node_id) else {
        return (String::new(), payloads);
    };
    node.input_payloads = payloads.clone();

    let feedback_text = if node.feedback.is_empty() {
        String::new()
    } else {
        node.feedback
            .iter()
            .map(|f| format!("- [{:?} by {}]: {}", f.kind, f.author, f.message))
            .collect::<Vec<_>>()
            .join("\n")
    };
    template_vars.insert("feedback".to_owned(), feedback_text.clone());

    let mut prompt = node.prompt.clone();
    let mut had_placeholder = false;
    for (k, v) in &template_vars {
        let token = format!("{{{{{k}}}}}");
        if prompt.contains(&token) {
            had_placeholder = true;
            prompt = prompt.replace(&token, v);
        }
    }

    // If incoming dataflow payloads exist and weren't explicitly templated into the prompt,
    // append a clean structured `<upstream_dataflow>` section so data always flows faithfully.
    if !payloads.is_empty() && !had_placeholder {
        prompt.push_str("\n\n<upstream_dataflow>\n");
        for (k, v) in &payloads {
            let (snippet, _) = truncate_chars(v, 6_000);
            prompt.push_str(&format!("### {k}\n{snippet}\n\n"));
        }
        prompt.push_str("</upstream_dataflow>");
    }

    if !feedback_text.is_empty() && !node.prompt.contains("{{feedback}}") {
        prompt.push_str("\n\n<node_feedback>\n");
        prompt.push_str(&feedback_text);
        prompt.push_str("\n</node_feedback>");
    }

    if let Some(contract) = &node.return_contract {
        let instructions = contract.render_prompt_instructions();
        if !instructions.is_empty() {
            prompt.push_str("\n\n");
            prompt.push_str(&instructions);
        }
    }

    (prompt, payloads)
}

/// Resets `node_id` and its transitive forward downstream nodes so they can re-execute with new feedback.
pub fn reset_node_and_downstream(graph: &mut WorkflowGraph, start_node_id: &str) {
    let mut affected = BTreeSet::new();
    let mut queue = VecDeque::new();
    queue.push_back(start_node_id.to_owned());
    while let Some(id) = queue.pop_front() {
        if !affected.insert(id.clone()) {
            continue;
        }
        for edge in &graph.edges {
            if !edge.is_feedback_edge && edge.from == id {
                queue.push_back(edge.to.clone());
            }
        }
    }
    for edge in &mut graph.edges {
        if !edge.is_feedback_edge && (affected.contains(&edge.from) || affected.contains(&edge.to)) {
            if affected.contains(&edge.from) {
                edge.state = EdgeFlowState::Idle;
                edge.last_payload_preview = None;
            } else if affected.contains(&edge.to) && edge.state == EdgeFlowState::Transferred {
                edge.state = EdgeFlowState::Satisfied;
            }
        }
    }
    for node in &mut graph.nodes {
        if affected.contains(&node.id) {
            let is_start = node.id == start_node_id;
            node.status = if is_start { WorkflowNodeStatus::Ready } else { WorkflowNodeStatus::Waiting };
            node.output = None;
            node.return_validation = None;
            node.error = None;
            node.ended_ms = None;
            if !is_start {
                node.task_id = None;
                node.input_payloads.clear();
            }
        }
    }
}

/// Applies submitted feedback to a node and updates state transitions.
/// Returns `true` if the execution loop should wake up / resume.
pub fn apply_node_feedback(
    graph: &mut WorkflowGraph,
    node_id: &str,
    fb: NodeFeedback,
    rerun: bool,
) -> IdeResult<bool> {
    let (old_status, kind, msg, author) = {
        let node = graph
            .node_mut(node_id)
            .ok_or_else(|| IdeError::not_found(format!("workflow node `{node_id}` not found")))?;
        let old = node.status;
        let kind = fb.kind;
        let msg = fb.message.clone();
        let author = fb.author.clone();
        node.feedback.push(fb);
        (old, kind, msg, author)
    };

    graph.record_event(
        Some(node_id.to_owned()),
        format!("{old_status:?}"),
        format!("{old_status:?}"),
        format!("Feedback ({kind:?}) from {author}: {}", truncate_chars(&msg, 120).0),
    );

    if rerun {
        reset_node_and_downstream(graph, node_id);
        graph.record_event(
            Some(node_id.to_owned()),
            format!("{old_status:?}"),
            "Ready",
            "Re-queued node and downstream subgraph with feedback",
        );
        return Ok(true);
    }

    match old_status {
        WorkflowNodeStatus::WaitingFeedback => match kind {
            FeedbackKind::Approve => {
                let is_gate = graph.node(node_id).is_some_and(|n| n.kind == WorkflowNodeKind::FeedbackGate);
                if let Some(n) = graph.node_mut(node_id) {
                    if is_gate {
                        n.status = WorkflowNodeStatus::Completed;
                        n.ended_ms = Some(now_ms());
                        n.output = Some(if msg.trim().is_empty() {
                            "Approved".to_owned()
                        } else {
                            format!("Approved: {}", msg.trim())
                        });
                    } else {
                        n.status = WorkflowNodeStatus::Ready;
                    }
                }
                graph.record_event(
                    Some(node_id.to_owned()),
                    "WaitingFeedback",
                    if is_gate { "Completed" } else { "Ready" },
                    "Unblocked by approval feedback",
                );
                Ok(true)
            }
            FeedbackKind::RequestRevision | FeedbackKind::Reject => {
                // Check if there is an explicit feedback edge (`OnFeedbackRejected`) pointing back to an upstream node.
                let rework_target = graph
                    .edges
                    .iter()
                    .find(|e| {
                        e.from == node_id
                            && (e.is_feedback_edge || matches!(e.condition, EdgeCondition::OnFeedbackRejected))
                    })
                    .map(|e| (e.id.clone(), e.to.clone()));
                if let Some((edge_id, target_id)) = rework_target {
                    let can_rework = graph
                        .node(&target_id)
                        .is_some_and(|t| t.attempt <= t.max_retries.max(1));
                    if can_rework {
                        if let Some(target) = graph.node_mut(&target_id) {
                            target.feedback.push(NodeFeedback {
                                id: format!("fb-{}", uuid::Uuid::new_v4().simple()),
                                node_id: target_id.clone(),
                                source: FeedbackSource::Orchestrator,
                                author: format!("feedback:{node_id}"),
                                kind: FeedbackKind::RequestRevision,
                                message: msg.clone(),
                                created_ms: now_ms(),
                            });
                        }
                        if let Some(edge) = graph.edges.iter_mut().find(|e| e.id == edge_id) {
                            edge.state = EdgeFlowState::Transferred;
                            edge.last_payload_preview = Some(truncate_chars(&msg, MAX_PAYLOAD_PREVIEW_CHARS).0);
                        }
                        reset_node_and_downstream(graph, &target_id);
                        graph.record_event(
                            Some(target_id),
                            "Completed",
                            "Ready",
                            format!("Rework triggered via feedback edge from `{node_id}`"),
                        );
                        return Ok(true);
                    }
                }
                if let Some(n) = graph.node_mut(node_id) {
                    n.status = WorkflowNodeStatus::Failed;
                    n.ended_ms = Some(now_ms());
                    n.error = Some(if msg.trim().is_empty() {
                        "Rejected by feedback".to_owned()
                    } else {
                        format!("Rejected: {}", msg.trim())
                    });
                }
                graph.record_event(
                    Some(node_id.to_owned()),
                    "WaitingFeedback",
                    "Failed",
                    "Rejected by feedback",
                );
                Ok(true)
            }
            FeedbackKind::Comment | FeedbackKind::Warning => Ok(false),
        },
        _ => Ok(false),
    }
}

// ---------------------------------------------------------------------------
// JSON & Markdown Helpers
// ---------------------------------------------------------------------------

fn extract_json_value(text: &str) -> Option<Value> {
    if let Ok(v) = serde_json::from_str::<Value>(text)
        && (v.is_object() || v.is_array())
    {
        return Some(v);
    }
    // Look for fenced ```json ... ``` or ``` ... ``` blocks.
    let mut rest = text;
    while let Some(start) = rest.find("```") {
        let after_fence = &rest[start + 3..];
        let Some(nl) = after_fence.find('\n') else {
            break;
        };
        let body = &after_fence[nl + 1..];
        let Some(end) = body.find("```") else {
            break;
        };
        let candidate = body[..end].trim();
        if let Ok(v) = serde_json::from_str::<Value>(candidate)
            && (v.is_object() || v.is_array())
        {
            return Some(v);
        }
        rest = &body[end + 3..];
    }
    // Fallback: locate outermost `{ ... }`.
    let first = text.find('{')?;
    let last = text.rfind('}')?;
    if last > first {
        serde_json::from_str::<Value>(&text[first..=last]).ok()
    } else {
        None
    }
}

fn json_has_path(obj: &serde_json::Map<String, Value>, path: &str) -> bool {
    let mut parts = path.split('.');
    let Some(first) = parts.next() else {
        return false;
    };
    let Some(mut cur) = obj.get(first) else {
        return false;
    };
    for part in parts {
        let Some(next) = cur.as_object().and_then(|m| m.get(part)) else {
            return false;
        };
        cur = next;
    }
    !cur.is_null()
}

fn extract_node_field(node: &WorkflowNode, field: &str) -> Option<String> {
    let raw = node
        .return_validation
        .as_ref()
        .and_then(|v| v.extracted_json.as_deref())
        .or(node.output.as_deref())?;
    let val = extract_json_value(raw)?;
    let mut cur = &val;
    for part in field.split('.') {
        cur = cur.as_object()?.get(part)?;
    }
    match cur {
        Value::String(s) => Some(s.clone()),
        Value::Null => None,
        other => Some(other.to_string()),
    }
}

fn extract_markdown_headings(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            let rest = trimmed.trim_start_matches('#');
            if rest.len() < trimmed.len() && rest.starts_with(' ') {
                Some(rest.trim().to_ascii_lowercase())
            } else {
                None
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Live Graph State Machine Manager
// ---------------------------------------------------------------------------

struct GraphRunControl {
    cancel: CancellationToken,
    paused: AtomicBool,
    running: AtomicBool,
    notify: Notify,
}

impl GraphRunControl {
    fn new() -> Self {
        Self {
            cancel: CancellationToken::new(),
            paused: AtomicBool::new(false),
            running: AtomicBool::new(false),
            notify: Notify::new(),
        }
    }
}

/// A graph restored from disk cannot have a live run loop: anything persisted as in-flight was
/// interrupted (IDE restart or crash). Park it as `Paused` so the user can explicitly resume it.
fn interrupt_stale_graph(g: &mut WorkflowGraph) {
    if !matches!(g.status, WorkflowGraphStatus::Running) {
        return;
    }
    for n in &mut g.nodes {
        if n.status == WorkflowNodeStatus::Running {
            n.status = WorkflowNodeStatus::Ready;
        }
    }
    g.status = WorkflowGraphStatus::Paused;
    g.record_event(None, "Running", "Paused", "Interrupted by IDE restart; resume to continue");
}

/// Host-level graph state machine manager embedded inside [`AgentDispatcher`].
#[derive(Default)]
pub struct WorkflowManager {
    graphs: RwLock<HashMap<String, WorkflowGraph>>,
    runs: Mutex<HashMap<String, Arc<GraphRunControl>>>,
    persist_dir: RwLock<Option<PathBuf>>,
    /// Host Tokio runtime used to spawn graph run loops when called from a non-runtime thread
    /// (e.g. synchronous Tauri commands on the main thread).
    runtime: RwLock<Option<tokio::runtime::Handle>>,
}

impl WorkflowManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Installs the host Tokio runtime used to drive graph executions.
    pub fn set_runtime(&self, handle: tokio::runtime::Handle) {
        *self.runtime.write() = Some(handle);
    }

    fn runtime_handle(&self) -> IdeResult<tokio::runtime::Handle> {
        tokio::runtime::Handle::try_current()
            .ok()
            .or_else(|| self.runtime.read().clone())
            .ok_or_else(|| IdeError::internal("no Tokio runtime available to execute workflow graph"))
    }

    /// Configures a persistence directory (`<state_dir>/workflows/`) so planned/executed graphs survive restarts.
    pub fn set_persist_dir(&self, dir: PathBuf) {
        *self.persist_dir.write() = Some(dir);
    }

    fn persist_graph(&self, graph: &WorkflowGraph) {
        let Some(dir) = self.persist_dir.read().clone() else {
            return;
        };
        let key = graph.owner_task_id.as_deref().unwrap_or(&graph.id);
        let safe: String = key
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
            .collect();
        let path = dir.join(format!("{safe}.json"));
        let list: Vec<WorkflowGraph> = self
            .graphs
            .read()
            .values()
            .filter(|g| g.owner_task_id == graph.owner_task_id)
            .cloned()
            .collect();
        let _ = std::fs::create_dir_all(&dir);
        if let Ok(bytes) = serde_json::to_vec_pretty(&list) {
            let _ = std::fs::write(path, bytes);
        }
    }

    fn load_persisted_for_task(&self, task_id: &str) {
        let Some(dir) = self.persist_dir.read().clone() else {
            return;
        };
        let safe: String = task_id
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
            .collect();
        let path = dir.join(format!("{safe}.json"));
        let Ok(bytes) = std::fs::read(&path) else {
            return;
        };
        let Ok(list) = serde_json::from_slice::<Vec<WorkflowGraph>>(&bytes) else {
            return;
        };
        let mut map = self.graphs.write();
        for mut g in list {
            if map.contains_key(&g.id) {
                continue;
            }
            interrupt_stale_graph(&mut g);
            map.insert(g.id.clone(), g);
        }
    }

    fn emit_graph(&self, dispatcher: &AgentDispatcher, graph: &WorkflowGraph) {
        self.persist_graph(graph);
        let Some(task_id) = graph.owner_task_id.as_deref() else {
            return;
        };
        dispatcher.emit_to_task_owner(
            task_id,
            graph.owner_window.as_deref(),
            AgentEvent::WorkflowGraph { task: task_id.to_owned(), graph: Box::new(graph.clone()) },
        );
    }

    fn control_for(&self, graph_id: &str) -> Arc<GraphRunControl> {
        self.runs
            .lock()
            .entry(graph_id.to_owned())
            .or_insert_with(|| Arc::new(GraphRunControl::new()))
            .clone()
    }

    pub fn list(&self, owner_task_id: Option<&str>) -> Vec<WorkflowGraph> {
        if let Some(tid) = owner_task_id {
            self.load_persisted_for_task(tid);
        }
        let mut out: Vec<WorkflowGraph> = self
            .graphs
            .read()
            .values()
            .filter(|g| owner_task_id.is_none_or(|tid| g.owner_task_id.as_deref() == Some(tid)))
            .cloned()
            .collect();
        out.sort_by(|a, b| b.updated_ms.total_cmp(&a.updated_ms));
        out
    }

    pub fn get(&self, graph_id: &str) -> Option<WorkflowGraph> {
        self.graphs.read().get(graph_id).cloned()
    }

    /// Plans and validates a new execution dataflow graph, emitting it to the UI immediately.
    pub fn plan(
        &self,
        dispatcher: &AgentDispatcher,
        spec: WorkflowPlanSpec,
        owner_task_id: Option<String>,
        owner_window: Option<String>,
        policy: Option<&ThoughtDispatchPolicy>,
    ) -> IdeResult<WorkflowGraph> {
        let graph = build_and_validate_graph(spec, owner_task_id, owner_window, policy)?;
        self.graphs.write().insert(graph.id.clone(), graph.clone());
        self.emit_graph(dispatcher, &graph);
        Ok(graph)
    }

    /// Starts (or resumes) asynchronous graph state-machine execution.
    pub fn start_execution(
        self: &Arc<Self>,
        dispatcher: Arc<AgentDispatcher>,
        graph_id: &str,
        approve: bool,
    ) -> IdeResult<WorkflowGraph> {
        // Resolve the runtime before touching state so a failure never leaves a graph marked `Running`
        // without a live run loop behind it.
        let runtime = self.runtime_handle()?;
        let snapshot = {
            let mut map = self.graphs.write();
            let graph = map
                .get_mut(graph_id)
                .ok_or_else(|| IdeError::not_found(format!("workflow graph `{graph_id}` not found")))?;
            if graph.require_approval && graph.status == WorkflowGraphStatus::Planned && !approve {
                return Err(IdeError::invalid(
                    "this planned workflow graph requires explicit user approval before execution",
                ));
            }
            if approve {
                graph.require_approval = false;
            }
            let prev = format!("{:?}", graph.status);
            graph.status = WorkflowGraphStatus::Running;
            if graph.started_ms.is_none() {
                graph.started_ms = Some(now_ms());
            }
            graph.ended_ms = None;
            graph.record_event(None, prev, "Running", "Graph state machine started");
            graph.clone()
        };
        self.emit_graph(&dispatcher, &snapshot);

        let ctrl = self.control_for(graph_id);
        ctrl.paused.store(false, Ordering::Release);
        if ctrl.running.swap(true, Ordering::AcqRel) {
            ctrl.notify.notify_waiters();
            return Ok(snapshot);
        }

        // Fresh cancellation token if previously cancelled.
        let fresh_ctrl = if ctrl.cancel.is_cancelled() {
            let c = Arc::new(GraphRunControl::new());
            c.running.store(true, Ordering::Release);
            self.runs.lock().insert(graph_id.to_owned(), c.clone());
            c
        } else {
            ctrl
        };

        let mgr = Arc::clone(self);
        let gid = graph_id.to_owned();
        runtime.spawn(async move {
            mgr.run_loop(dispatcher, gid, fresh_ctrl).await;
        });

        Ok(snapshot)
    }

    /// Controls an existing graph (`Approve`, `Execute`, `Pause`, `Resume`, `Cancel`).
    pub fn control(
        self: &Arc<Self>,
        dispatcher: Arc<AgentDispatcher>,
        graph_id: &str,
        action: WorkflowControlAction,
    ) -> IdeResult<WorkflowGraph> {
        match action {
            WorkflowControlAction::Approve => self.start_execution(dispatcher, graph_id, true),
            WorkflowControlAction::Execute => self.start_execution(dispatcher, graph_id, false),
            WorkflowControlAction::Pause => {
                let ctrl = self.control_for(graph_id);
                ctrl.paused.store(true, Ordering::Release);
                let snap = {
                    let mut map = self.graphs.write();
                    let g = map
                        .get_mut(graph_id)
                        .ok_or_else(|| IdeError::not_found(format!("workflow graph `{graph_id}` not found")))?;
                    let prev = format!("{:?}", g.status);
                    if g.status == WorkflowGraphStatus::Running {
                        g.status = WorkflowGraphStatus::Paused;
                        g.record_event(None, prev, "Paused", "Paused by control action");
                    }
                    g.clone()
                };
                self.emit_graph(&dispatcher, &snap);
                Ok(snap)
            }
            WorkflowControlAction::Resume => self.start_execution(dispatcher, graph_id, true),
            WorkflowControlAction::Cancel => {
                let ctrl = self.control_for(graph_id);
                ctrl.cancel.cancel();
                ctrl.notify.notify_waiters();
                let (snap, running_tasks) = {
                    let mut map = self.graphs.write();
                    let g = map
                        .get_mut(graph_id)
                        .ok_or_else(|| IdeError::not_found(format!("workflow graph `{graph_id}` not found")))?;
                    let prev = format!("{:?}", g.status);
                    let mut to_stop = Vec::new();
                    for node in &mut g.nodes {
                        if !node.status.is_terminal() {
                            if node.status == WorkflowNodeStatus::Running
                                && let Some(tid) = node.task_id.clone()
                            {
                                to_stop.push((tid, node.resolved_window.clone().or_else(|| node.window.clone())));
                            }
                            node.status = WorkflowNodeStatus::Cancelled;
                            node.ended_ms = Some(now_ms());
                        }
                    }
                    g.status = WorkflowGraphStatus::Cancelled;
                    g.ended_ms = Some(now_ms());
                    g.record_event(None, prev, "Cancelled", "Workflow cancelled");
                    (g.clone(), to_stop)
                };
                for (tid, win) in running_tasks {
                    let _ = dispatcher.stop(&tid, win.as_deref(), snap.owner_window.as_deref(), snap.owner_window.as_deref(), false);
                }
                self.emit_graph(&dispatcher, &snap);
                Ok(snap)
            }
        }
    }

    /// Submits feedback on a node (from User, Orchestrator, Worker, or System) and wakes/resumes the graph if needed.
    #[allow(clippy::too_many_arguments)]
    pub fn submit_feedback(
        self: &Arc<Self>,
        dispatcher: Arc<AgentDispatcher>,
        graph_id: &str,
        node_id: &str,
        source: FeedbackSource,
        author: impl Into<String>,
        kind: FeedbackKind,
        message: impl Into<String>,
        rerun: bool,
    ) -> IdeResult<WorkflowGraph> {
        let fb = NodeFeedback {
            id: format!("fb-{}", uuid::Uuid::new_v4().simple()),
            node_id: node_id.to_owned(),
            source,
            author: author.into(),
            kind,
            message: message.into(),
            created_ms: now_ms(),
        };
        let (snap, should_wake) = {
            let mut map = self.graphs.write();
            let g = map
                .get_mut(graph_id)
                .ok_or_else(|| IdeError::not_found(format!("workflow graph `{graph_id}` not found")))?;
            let wake = apply_node_feedback(g, node_id, fb, rerun)?;
            if wake && matches!(g.status, WorkflowGraphStatus::WaitingFeedback | WorkflowGraphStatus::Completed | WorkflowGraphStatus::Failed) {
                g.status = WorkflowGraphStatus::Running;
                g.ended_ms = None;
            }
            (g.clone(), wake)
        };
        self.emit_graph(&dispatcher, &snap);
        if should_wake {
            let ctrl = self.control_for(graph_id);
            if ctrl.running.load(Ordering::Acquire) {
                ctrl.notify.notify_waiters();
            } else {
                let _ = self.start_execution(dispatcher, graph_id, true);
            }
        }
        Ok(self.get(graph_id).unwrap_or(snap))
    }

    /// Waits for a graph to reach a settled state (`Completed`, `Failed`, `Cancelled`, or `WaitingFeedback`).
    pub async fn wait_until_settled(
        &self,
        graph_id: &str,
        timeout_secs: Option<u64>,
        cancel: Option<&CancellationToken>,
    ) -> IdeResult<WorkflowGraph> {
        let deadline = timeout_secs.map(|s| tokio::time::Instant::now() + Duration::from_secs(s));
        let ctrl = self.control_for(graph_id);
        loop {
            let g = self
                .get(graph_id)
                .ok_or_else(|| IdeError::not_found(format!("workflow graph `{graph_id}` not found")))?;
            if matches!(
                g.status,
                WorkflowGraphStatus::Completed
                    | WorkflowGraphStatus::Failed
                    | WorkflowGraphStatus::Cancelled
                    | WorkflowGraphStatus::WaitingFeedback
                    | WorkflowGraphStatus::Paused
            ) {
                return Ok(g);
            }
            if cancel.is_some_and(CancellationToken::is_cancelled) {
                return Ok(g);
            }
            if let Some(dl) = deadline
                && tokio::time::Instant::now() >= dl
            {
                return Ok(g);
            }
            tokio::select! {
                _ = ctrl.notify.notified() => {}
                _ = tokio::time::sleep(Duration::from_millis(250)) => {}
            }
        }
    }

    async fn run_loop(
        self: Arc<Self>,
        dispatcher: Arc<AgentDispatcher>,
        graph_id: String,
        ctrl: Arc<GraphRunControl>,
    ) {
        let mut active_nodes: HashSet<String> = HashSet::new();
        let (done_tx, mut done_rx) = tokio::sync::mpsc::unbounded_channel::<String>();

        loop {
            if ctrl.cancel.is_cancelled() {
                break;
            }
            if ctrl.paused.load(Ordering::Acquire) {
                tokio::select! {
                    _ = ctrl.notify.notified() => continue,
                    _ = tokio::time::sleep(Duration::from_millis(300)) => continue,
                }
            }

            // Evaluate transitions and gather nodes ready to launch.
            let (ready_to_launch, snapshot_opt, settled_status) = {
                let mut map = self.graphs.write();
                let Some(g) = map.get_mut(&graph_id) else {
                    break;
                };
                if g.status == WorkflowGraphStatus::Cancelled {
                    break;
                }
                let ready = evaluate_graph_transitions(g);
                let to_launch: Vec<String> =
                    ready.into_iter().filter(|id| !active_nodes.contains(id)).collect();

                if to_launch.is_empty() && active_nodes.is_empty() {
                    let any_waiting_fb = g.nodes.iter().any(|n| n.status == WorkflowNodeStatus::WaitingFeedback);
                    let any_failed = g.nodes.iter().any(|n| n.status == WorkflowNodeStatus::Failed);
                    let next_graph_status = if any_waiting_fb {
                        WorkflowGraphStatus::WaitingFeedback
                    } else if any_failed {
                        WorkflowGraphStatus::Failed
                    } else {
                        WorkflowGraphStatus::Completed
                    };
                    if g.status != next_graph_status {
                        let prev = format!("{:?}", g.status);
                        g.status = next_graph_status;
                        if matches!(next_graph_status, WorkflowGraphStatus::Completed | WorkflowGraphStatus::Failed) {
                            g.ended_ms = Some(now_ms());
                        }
                        g.record_event(None, prev, format!("{next_graph_status:?}"), "Graph settled");
                    }
                    (Vec::new(), Some(g.clone()), Some(next_graph_status))
                } else {
                    if g.status != WorkflowGraphStatus::Running {
                        let prev = format!("{:?}", g.status);
                        g.status = WorkflowGraphStatus::Running;
                        g.record_event(None, prev, "Running", "Advancing ready nodes");
                    }
                    (to_launch, Some(g.clone()), None)
                }
            };

            if let Some(snap) = snapshot_opt {
                self.emit_graph(&dispatcher, &snap);
            }

            if let Some(settled) = settled_status {
                ctrl.notify.notify_waiters();
                if settled == WorkflowGraphStatus::WaitingFeedback {
                    // Stay alive waiting for feedback to unblock a gate or trigger rework.
                    tokio::select! {
                        _ = ctrl.notify.notified() => continue,
                        _ = tokio::time::sleep(Duration::from_millis(500)) => continue,
                    }
                } else {
                    break;
                }
            }

            for node_id in ready_to_launch {
                active_nodes.insert(node_id.clone());
                let mgr = Arc::clone(&self);
                let disp = Arc::clone(&dispatcher);
                let gid = graph_id.clone();
                let nid = node_id.clone();
                let cancel = ctrl.cancel.clone();
                let tx = done_tx.clone();
                tokio::spawn(async move {
                    mgr.execute_single_node(disp, &gid, &nid, &cancel).await;
                    let _ = tx.send(nid);
                });
            }

            // Wait for any active node to complete or a control/feedback notification.
            tokio::select! {
                Some(finished) = done_rx.recv() => {
                    active_nodes.remove(&finished);
                    while let Ok(more) = done_rx.try_recv() {
                        active_nodes.remove(&more);
                    }
                }
                _ = ctrl.notify.notified() => {}
                _ = tokio::time::sleep(Duration::from_millis(500)) => {}
            }
        }

        ctrl.running.store(false, Ordering::Release);
        ctrl.notify.notify_waiters();
    }

    async fn execute_single_node(
        &self,
        dispatcher: Arc<AgentDispatcher>,
        graph_id: &str,
        node_id: &str,
        cancel: &CancellationToken,
    ) {
        let (kind, owner_window, node_cfg, resolved_prompt) = {
            let mut map = self.graphs.write();
            let Some(g) = map.get_mut(graph_id) else {
                return;
            };
            let (prompt, _payloads) = resolve_node_dataflow(g, node_id);
            let owner_window = g.owner_window.clone();
            let Some(node) = g.node_mut(node_id) else {
                return;
            };
            let kind = node.kind;
            node.attempt += 1;
            node.started_ms = Some(now_ms());
            node.ended_ms = None;
            node.error = None;
            match kind {
                WorkflowNodeKind::FeedbackGate => {
                    node.status = WorkflowNodeStatus::WaitingFeedback;
                    let snap_node = node.clone();
                    g.record_event(
                        Some(node_id.to_owned()),
                        "Ready",
                        "WaitingFeedback",
                        "Waiting at feedback gate for approval or revision",
                    );
                    let snap = g.clone();
                    drop(map);
                    self.emit_graph(&dispatcher, &snap);
                    let _ = snap_node;
                    return;
                }
                _ => {
                    node.status = WorkflowNodeStatus::Running;
                    let snap_node = node.clone();
                    g.record_event(
                        Some(node_id.to_owned()),
                        "Ready",
                        "Running",
                        format!("Executing node (attempt {})", snap_node.attempt),
                    );
                    let snap = g.clone();
                    drop(map);
                    self.emit_graph(&dispatcher, &snap);
                    (kind, owner_window, snap_node, prompt)
                }
            }
        };

        match kind {
            WorkflowNodeKind::FeedbackGate => {}
            WorkflowNodeKind::Condition => {
                // Deterministic pass-through node: aggregates upstream payloads into JSON for conditional edge routing.
                let payload_json = serde_json::to_string_pretty(&node_cfg.input_payloads).unwrap_or_else(|_| "{}".into());
                self.finish_node(
                    &dispatcher,
                    graph_id,
                    node_id,
                    Ok((payload_json, None, None)),
                );
            }
            WorkflowNodeKind::Synthesize if node_cfg.provider.is_none() => {
                // Pure deterministic aggregator when no worker provider is assigned.
                let mut synthesized = String::new();
                if !node_cfg.prompt.trim().is_empty() {
                    synthesized.push_str(node_cfg.prompt.trim());
                    synthesized.push_str("\n\n");
                }
                for (k, v) in &node_cfg.input_payloads {
                    synthesized.push_str(&format!("## {k}\n{v}\n\n"));
                }
                let final_out = if synthesized.trim().is_empty() {
                    "Synthesized all upstream nodes.".to_owned()
                } else {
                    synthesized.trim().to_owned()
                };
                self.finish_node(&dispatcher, graph_id, node_id, Ok((final_out, None, None)));
            }
            WorkflowNodeKind::Agent | WorkflowNodeKind::Synthesize => {
                let Some(provider) = node_cfg.provider.clone() else {
                    self.finish_node(
                        &dispatcher,
                        graph_id,
                        node_id,
                        Err("agent node has no provider assigned".to_owned()),
                    );
                    return;
                };
                let mut config = Vec::new();
                if let Some(model_val) = node_cfg.model.clone().filter(|m| !m.trim().is_empty()) {
                    let model_id = dispatcher
                        .list_providers(node_cfg.window.as_deref(), owner_window.as_deref())
                        .ok()
                        .and_then(|(_, ps)| {
                            ps.into_iter()
                                .find(|p| p.id == provider)
                                .and_then(|p| p.config.into_iter().find(|o| o.category.as_deref() == Some("model")))
                                .map(|o| o.id)
                        })
                        .unwrap_or_else(|| "model".to_owned());
                    config.push(AgentConfigChoice { id: model_id, value: model_val });
                }

                let req = NewAgentTask {
                    provider: provider.clone(),
                    prompt: AgentPrompt { text: resolved_prompt, ..Default::default() },
                    config,
                    isolation: node_cfg.isolation,
                    ..Default::default()
                };

                let spawn_res = dispatcher
                    .spawn(
                        node_cfg.window.as_deref(),
                        owner_window.as_deref(),
                        owner_window.as_deref(),
                        Some("ThoughtWorker:Graph"),
                        req,
                    )
                    .await;

                let (win, task) = match spawn_res {
                    Ok(pair) => pair,
                    Err(e) => {
                        self.finish_node(&dispatcher, graph_id, node_id, Err(e.message));
                        return;
                    }
                };

                // Record live worker task link immediately so UI shows the live worker badge & link.
                {
                    let mut map = self.graphs.write();
                    if let Some(g) = map.get_mut(graph_id) {
                        if let Some(n) = g.node_mut(node_id) {
                            n.task_id = Some(task.id.clone());
                            n.resolved_window = Some(win.window.clone());
                        }
                        let snap = g.clone();
                        drop(map);
                        self.emit_graph(&dispatcher, &snap);
                    }
                }

                let timeout_secs = node_cfg.timeout_secs.map(u64::from);
                let mut wait_res = match dispatcher
                    .wait_for_task(&task.id, Some(&win.window), owner_window.as_deref(), timeout_secs, Some(cancel))
                    .await
                {
                    Ok(res) => res,
                    Err(e) => {
                        self.finish_node(&dispatcher, graph_id, node_id, Err(e.message));
                        return;
                    }
                };

                if cancel.is_cancelled() {
                    return;
                }

                if matches!(wait_res.status, Some(AgentStatus::Failed)) {
                    let err_msg = wait_res
                        .error
                        .unwrap_or_else(|| format!("worker task `{}` failed", task.id));
                    self.finish_node(&dispatcher, graph_id, node_id, Err(err_msg));
                    return;
                }

                let raw_reply = wait_res.reply.clone().unwrap_or_default();
                let mut contract_retries = 0u32;
                let (mut effective_reply, mut validation) = match &node_cfg.return_contract {
                    Some(contract) => {
                        let (eff, val) = contract.validate_and_apply(&raw_reply);
                        (eff, Some(val))
                    }
                    None => (truncate_chars(&raw_reply, MAX_RAW_OUTPUT_CHARS).0, None),
                };

                // Strict contract auto-correction retry loop on the SAME worker session.
                while let (Some(contract), Some(val)) = (&node_cfg.return_contract, &validation)
                    && contract.strict
                    && !val.valid
                    && contract_retries < node_cfg.max_retries
                {
                    contract_retries += 1;
                    let fix_prompt = format!(
                        "Your previous reply did not satisfy the required return contract:\n- {}\n\n\
                         Please resend ONLY a corrected final response matching:\n{}",
                        val.warnings.join("\n- "),
                        contract.render_prompt_instructions()
                    );
                    if dispatcher
                        .dispatch(
                            &task.id,
                            Some(&win.window),
                            owner_window.as_deref(),
                            owner_window.as_deref(),
                            Some("ThoughtWorker:ContractRetry"),
                            AgentPrompt { text: fix_prompt, ..Default::default() },
                            false,
                        )
                        .await
                        .is_err()
                    {
                        break;
                    }
                    match dispatcher
                        .wait_for_task(&task.id, Some(&win.window), owner_window.as_deref(), timeout_secs, Some(cancel))
                        .await
                    {
                        Ok(retry_res) => {
                            wait_res = retry_res;
                            let next_raw = wait_res.reply.clone().unwrap_or_default();
                            let (eff, next_val) = contract.validate_and_apply(&next_raw);
                            effective_reply = eff;
                            validation = Some(next_val);
                        }
                        Err(_) => break,
                    }
                }

                let strict_failed = node_cfg
                    .return_contract
                    .as_ref()
                    .is_some_and(|c| c.strict)
                    && validation.as_ref().is_some_and(|v| !v.valid);

                self.finish_node(
                    &dispatcher,
                    graph_id,
                    node_id,
                    Ok((effective_reply, validation, strict_failed.then_some("Return contract validation failed"))),
                );
            }
        }
    }

    fn finish_node(
        &self,
        dispatcher: &AgentDispatcher,
        graph_id: &str,
        node_id: &str,
        outcome: Result<(String, Option<ReturnValidationResult>, Option<&str>), String>,
    ) {
        let snap = {
            let mut map = self.graphs.write();
            let Some(g) = map.get_mut(graph_id) else {
                return;
            };
            match outcome {
                Ok((output, validation, strict_pause_reason)) => {
                    let mut auto_feedback = Vec::new();
                    if let Some(ref val) = validation
                        && !val.warnings.is_empty()
                    {
                        auto_feedback.push(NodeFeedback {
                            id: format!("fb-{}", uuid::Uuid::new_v4().simple()),
                            node_id: node_id.to_owned(),
                            source: FeedbackSource::System,
                            author: "ReturnContract".to_owned(),
                            kind: FeedbackKind::Warning,
                            message: val.warnings.join("; "),
                            created_ms: now_ms(),
                        });
                    }
                    // Auto-collect worker self-reported `feedback` / `risks` / `blockers` if present in JSON output.
                    if let Some(val_json) = validation.as_ref().and_then(|v| v.extracted_json.as_deref())
                        && let Ok(parsed) = serde_json::from_str::<Value>(val_json)
                        && let Some(obj) = parsed.as_object()
                    {
                        for key in ["feedback", "blockers", "risks", "warnings"] {
                            if let Some(v) = obj.get(key) {
                                let msg = match v {
                                    Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
                                    Value::Array(arr) if !arr.is_empty() => Some(
                                        arr.iter()
                                            .filter_map(|x| x.as_str().map(str::to_owned).or_else(|| Some(x.to_string())))
                                            .collect::<Vec<_>>()
                                            .join("; "),
                                    ),
                                    _ => None,
                                };
                                if let Some(msg) = msg {
                                    auto_feedback.push(NodeFeedback {
                                        id: format!("fb-{}", uuid::Uuid::new_v4().simple()),
                                        node_id: node_id.to_owned(),
                                        source: FeedbackSource::Worker,
                                        author: key.to_owned(),
                                        kind: if key == "blockers" {
                                            FeedbackKind::Warning
                                        } else {
                                            FeedbackKind::Comment
                                        },
                                        message: truncate_chars(&msg, 500).0,
                                        created_ms: now_ms(),
                                    });
                                }
                            }
                        }
                    }

                    let next_status = if strict_pause_reason.is_some() {
                        WorkflowNodeStatus::WaitingFeedback
                    } else {
                        WorkflowNodeStatus::Completed
                    };
                    if let Some(n) = g.node_mut(node_id) {
                        n.output = Some(output);
                        n.return_validation = validation;
                        n.feedback.extend(auto_feedback);
                        n.status = next_status;
                        n.ended_ms = Some(now_ms());
                        if let Some(reason) = strict_pause_reason {
                            n.error = Some(reason.to_owned());
                        }
                    }
                    g.record_event(
                        Some(node_id.to_owned()),
                        "Running",
                        format!("{next_status:?}"),
                        strict_pause_reason.unwrap_or("Node completed"),
                    );
                }
                Err(err) => {
                    if let Some(n) = g.node_mut(node_id) {
                        n.status = WorkflowNodeStatus::Failed;
                        n.ended_ms = Some(now_ms());
                        n.error = Some(err.clone());
                        n.feedback.push(NodeFeedback {
                            id: format!("fb-{}", uuid::Uuid::new_v4().simple()),
                            node_id: node_id.to_owned(),
                            source: FeedbackSource::System,
                            author: "StateMachine".to_owned(),
                            kind: FeedbackKind::Warning,
                            message: err.clone(),
                            created_ms: now_ms(),
                        });
                    }
                    g.record_event(Some(node_id.to_owned()), "Running", "Failed", err);
                }
            }
            g.clone()
        };
        self.emit_graph(dispatcher, &snap);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_policy() -> ThoughtDispatchPolicy {
        ThoughtDispatchPolicy {
            agents: vec![
                DispatchableAgentRule {
                    provider_id: "claude".into(),
                    enabled: true,
                    model: Some("claude-sonnet".into()),
                    isolation: Some(Isolation::Worktree),
                    role_hint: Some("Backend".into()),
                    return_contract: None,
                },
                DispatchableAgentRule {
                    provider_id: "codex".into(),
                    enabled: false,
                    model: None,
                    isolation: None,
                    role_hint: None,
                    return_contract: None,
                },
            ],
            default_return_contract: Some(AgentReturnContract {
                format: ReturnFormat::Json,
                required_fields: vec!["status".into(), "summary".into()],
                schema: None,
                max_chars: Some(2000),
                instructions: None,
                strict: true,
            }),
            require_plan_approval: true,
        }
    }

    #[test]
    fn policy_enforces_allowed_agents_and_inherits_return_contract() {
        let pol = sample_policy();
        assert!(pol.is_provider_allowed("claude"));
        assert!(!pol.is_provider_allowed("codex"));
        assert!(!pol.is_provider_allowed("thought-agent"));

        // Reject disabled agent in plan.
        let bad = WorkflowPlanSpec {
            title: "Bad".into(),
            goal: "Test".into(),
            require_approval: None,
            nodes: vec![WorkflowNodeSpec {
                id: "n1".into(),
                title: "Step 1".into(),
                description: None,
                kind: WorkflowNodeKind::Agent,
                provider: Some("codex".into()),
                window: None,
                model: None,
                isolation: None,
                prompt: "Do it".into(),
                wait_condition: WaitCondition::All,
                return_contract: None,
                max_retries: None,
                timeout_secs: None,
            }],
            edges: vec![],
        };
        assert!(build_and_validate_graph(bad, None, None, Some(&pol)).is_err());

        // Accept allowed agent and inherit model, isolation, return contract, and approval requirement.
        let good = WorkflowPlanSpec {
            title: "Good".into(),
            goal: "Test".into(),
            require_approval: None,
            nodes: vec![WorkflowNodeSpec {
                id: "n1".into(),
                title: "Step 1".into(),
                description: None,
                kind: WorkflowNodeKind::Agent,
                provider: Some("claude".into()),
                window: None,
                model: None,
                isolation: None,
                prompt: "Do it".into(),
                wait_condition: WaitCondition::All,
                return_contract: None,
                max_retries: None,
                timeout_secs: None,
            }],
            edges: vec![],
        };
        let graph = build_and_validate_graph(good, Some("task-1".into()), None, Some(&pol)).unwrap();
        assert!(graph.require_approval);
        assert_eq!(graph.nodes[0].model.as_deref(), Some("claude-sonnet"));
        assert_eq!(graph.nodes[0].isolation, Isolation::Worktree);
        assert_eq!(graph.nodes[0].return_contract.as_ref().unwrap().format, ReturnFormat::Json);
    }

    fn one_node_spec() -> WorkflowPlanSpec {
        WorkflowPlanSpec {
            title: "G".into(),
            goal: "T".into(),
            require_approval: Some(true),
            nodes: vec![WorkflowNodeSpec {
                id: "n1".into(),
                title: "Step 1".into(),
                description: None,
                kind: WorkflowNodeKind::Agent,
                provider: Some("claude".into()),
                window: None,
                model: None,
                isolation: None,
                prompt: "Do it".into(),
                wait_condition: WaitCondition::All,
                return_contract: None,
                max_retries: None,
                timeout_secs: None,
            }],
            edges: vec![],
        }
    }

    /// Approving from a thread without a Tokio context (sync Tauri command on the main thread)
    /// must not panic: it falls back to the installed host runtime.
    #[test]
    fn approve_outside_tokio_context_uses_installed_runtime() {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        let dispatcher = Arc::new(AgentDispatcher::new());
        let mgr = dispatcher.workflows().clone();
        let graph = mgr.plan(&dispatcher, one_node_spec(), Some("task-x".into()), None, None).unwrap();
        assert!(tokio::runtime::Handle::try_current().is_err());

        // Without a runtime: clean error, graph stays Planned.
        assert!(mgr.control(dispatcher.clone(), &graph.id, WorkflowControlAction::Approve).is_err());
        assert_eq!(mgr.get(&graph.id).unwrap().status, WorkflowGraphStatus::Planned);

        mgr.set_runtime(rt.handle().clone());
        let started = mgr.control(dispatcher.clone(), &graph.id, WorkflowControlAction::Approve).unwrap();
        assert_eq!(started.status, WorkflowGraphStatus::Running);
        let _ = mgr.control(dispatcher.clone(), &graph.id, WorkflowControlAction::Cancel);
        rt.shutdown_background();
    }

    #[test]
    fn restored_running_graph_is_parked_as_paused() {
        let mut g = build_and_validate_graph(one_node_spec(), Some("t".into()), None, None).unwrap();
        g.status = WorkflowGraphStatus::Running;
        g.nodes[0].status = WorkflowNodeStatus::Running;
        interrupt_stale_graph(&mut g);
        assert_eq!(g.status, WorkflowGraphStatus::Paused);
        assert_eq!(g.nodes[0].status, WorkflowNodeStatus::Ready);
    }

    #[test]
    fn return_contract_validates_json_markdown_and_truncates() {
        let json_contract = AgentReturnContract {
            format: ReturnFormat::Json,
            required_fields: vec!["status".into(), "summary".into(), "artifacts".into()],
            schema: None,
            max_chars: Some(500),
            instructions: None,
            strict: true,
        };
        let (_, bad) = json_contract.validate_and_apply("Here is text without json");
        assert!(!bad.valid);
        assert_eq!(bad.missing_fields.len(), 3);

        let (eff, good) = json_contract.validate_and_apply(
            "Done!\n```json\n{\"status\":\"ok\",\"summary\":\"Built API\",\"artifacts\":[\"a.rs\"]}\n```",
        );
        assert!(good.valid);
        assert!(good.missing_fields.is_empty());
        assert!(eff.contains("\"Built API\""));

        let md_contract = AgentReturnContract {
            format: ReturnFormat::MarkdownSections,
            required_fields: vec!["Summary".into(), "Tests".into()],
            schema: None,
            max_chars: None,
            instructions: None,
            strict: false,
        };
        let (_, md_res) = md_contract.validate_and_apply("## Summary\nAll good\n## Tests\nPassed");
        assert!(md_res.valid);
    }

    #[test]
    fn state_machine_evaluates_wait_conditions_and_feedback_rework() {
        let spec = WorkflowPlanSpec {
            title: "Diamond + Gate".into(),
            goal: "Verify join & feedback".into(),
            require_approval: Some(false),
            nodes: vec![
                WorkflowNodeSpec {
                    id: "a".into(),
                    title: "A".into(),
                    description: None,
                    kind: WorkflowNodeKind::Agent,
                    provider: Some("claude".into()),
                    window: None,
                    model: None,
                    isolation: None,
                    prompt: "A".into(),
                    wait_condition: WaitCondition::All,
                    return_contract: None,
                    max_retries: Some(2),
                    timeout_secs: None,
                },
                WorkflowNodeSpec {
                    id: "b".into(),
                    title: "B".into(),
                    description: None,
                    kind: WorkflowNodeKind::Agent,
                    provider: Some("claude".into()),
                    window: None,
                    model: None,
                    isolation: None,
                    prompt: "B".into(),
                    wait_condition: WaitCondition::All,
                    return_contract: None,
                    max_retries: Some(1),
                    timeout_secs: None,
                },
                WorkflowNodeSpec {
                    id: "join_any".into(),
                    title: "Race Join".into(),
                    description: None,
                    kind: WorkflowNodeKind::Synthesize,
                    provider: None,
                    window: None,
                    model: None,
                    isolation: None,
                    prompt: "Combine {{inputs.from_a}}".into(),
                    wait_condition: WaitCondition::Any,
                    return_contract: None,
                    max_retries: None,
                    timeout_secs: None,
                },
                WorkflowNodeSpec {
                    id: "gate".into(),
                    title: "Human Review".into(),
                    description: None,
                    kind: WorkflowNodeKind::FeedbackGate,
                    provider: None,
                    window: None,
                    model: None,
                    isolation: None,
                    prompt: "Review".into(),
                    wait_condition: WaitCondition::All,
                    return_contract: None,
                    max_retries: None,
                    timeout_secs: None,
                },
            ],
            edges: vec![
                WorkflowEdgeSpec {
                    id: None,
                    from: "a".into(),
                    to: "join_any".into(),
                    label: Some("A result".into()),
                    data_key: Some("from_a".into()),
                    extract_field: None,
                    condition: EdgeCondition::OnSuccess,
                    is_feedback_edge: false,
                },
                WorkflowEdgeSpec {
                    id: None,
                    from: "b".into(),
                    to: "join_any".into(),
                    label: Some("B result".into()),
                    data_key: Some("from_b".into()),
                    extract_field: None,
                    condition: EdgeCondition::OnSuccess,
                    is_feedback_edge: false,
                },
                WorkflowEdgeSpec {
                    id: None,
                    from: "join_any".into(),
                    to: "gate".into(),
                    label: None,
                    data_key: None,
                    extract_field: None,
                    condition: EdgeCondition::OnSuccess,
                    is_feedback_edge: false,
                },
                WorkflowEdgeSpec {
                    id: None,
                    from: "gate".into(),
                    to: "a".into(),
                    label: Some("Rework A".into()),
                    data_key: None,
                    extract_field: None,
                    condition: EdgeCondition::OnFeedbackRejected,
                    is_feedback_edge: true,
                },
            ],
        };
        let mut graph = build_and_validate_graph(spec, None, None, None).unwrap();
        assert_eq!(graph.node("a").unwrap().status, WorkflowNodeStatus::Ready);
        assert_eq!(graph.node("b").unwrap().status, WorkflowNodeStatus::Ready);
        assert_eq!(graph.node("join_any").unwrap().status, WorkflowNodeStatus::Waiting);

        // Complete A -> WaitCondition::Any makes join_any Ready even while B is still Running.
        graph.node_mut("a").unwrap().status = WorkflowNodeStatus::Completed;
        graph.node_mut("a").unwrap().output = Some("payload-A".into());
        graph.node_mut("b").unwrap().status = WorkflowNodeStatus::Running;
        let ready = evaluate_graph_transitions(&mut graph);
        assert!(ready.contains(&"join_any".to_owned()));

        let (prompt, payloads) = resolve_node_dataflow(&mut graph, "join_any");
        assert_eq!(prompt, "Combine payload-A");
        assert_eq!(payloads.get("from_a").map(String::as_str), Some("payload-A"));

        // Move gate to WaitingFeedback and test rework feedback edge back to `a`.
        graph.node_mut("join_any").unwrap().status = WorkflowNodeStatus::Completed;
        graph.node_mut("gate").unwrap().status = WorkflowNodeStatus::WaitingFeedback;
        let wake = apply_node_feedback(
            &mut graph,
            "gate",
            NodeFeedback {
                id: "fb-1".into(),
                node_id: "gate".into(),
                source: FeedbackSource::User,
                author: "user".into(),
                kind: FeedbackKind::RequestRevision,
                message: "Add edge-case tests".into(),
                created_ms: 1.0,
            },
            false,
        )
        .unwrap();
        assert!(wake);
        assert_eq!(graph.node("a").unwrap().status, WorkflowNodeStatus::Ready);
        assert_eq!(graph.node("join_any").unwrap().status, WorkflowNodeStatus::Waiting);
        assert_eq!(graph.node("a").unwrap().feedback.len(), 1);
    }

    #[test]
    fn rejects_forward_cycle_but_allows_feedback_edge() {
        let cyclic = WorkflowPlanSpec {
            title: "Cyclic".into(),
            goal: "Fail".into(),
            require_approval: None,
            nodes: vec![
                WorkflowNodeSpec {
                    id: "a".into(),
                    title: "A".into(),
                    description: None,
                    kind: WorkflowNodeKind::Synthesize,
                    provider: None,
                    window: None,
                    model: None,
                    isolation: None,
                    prompt: "".into(),
                    wait_condition: WaitCondition::All,
                    return_contract: None,
                    max_retries: None,
                    timeout_secs: None,
                },
                WorkflowNodeSpec {
                    id: "b".into(),
                    title: "B".into(),
                    description: None,
                    kind: WorkflowNodeKind::Synthesize,
                    provider: None,
                    window: None,
                    model: None,
                    isolation: None,
                    prompt: "".into(),
                    wait_condition: WaitCondition::All,
                    return_contract: None,
                    max_retries: None,
                    timeout_secs: None,
                },
            ],
            edges: vec![
                WorkflowEdgeSpec {
                    id: None,
                    from: "a".into(),
                    to: "b".into(),
                    label: None,
                    data_key: None,
                    extract_field: None,
                    condition: EdgeCondition::OnSuccess,
                    is_feedback_edge: false,
                },
                WorkflowEdgeSpec {
                    id: None,
                    from: "b".into(),
                    to: "a".into(),
                    label: None,
                    data_key: None,
                    extract_field: None,
                    condition: EdgeCondition::OnSuccess,
                    is_feedback_edge: false,
                },
            ],
        };
        assert!(build_and_validate_graph(cyclic, None, None, None).is_err());
    }
}
