//! ThoughtReverie: dedicated background dreaming & meditation agent.
//!
//! Not directly used as an interactive chat agent by the user. Instead, ThoughtReverie
//! runs on an independent model or Model Gateway binding, strategically scans recent
//! unarchived agent conversations across projects, compares them against Shared Memory
//! (DuckDB) and LLM Wiki, distills high-frequency / hot knowledge into Q&A-formatted
//! Shared Memory entries, and synthesizes deeper multi-paragraph knowledge into
//! versioned LLM Wiki pages—making everything immediately accessible to all agents.

mod json_repair;
pub mod tiers;

pub use tiers::{ReverieLayerConfig, ReverieReasoningEffort, ReverieTier};
use tiers::{
    SECRET_API_KEY_L2, SECRET_API_KEY_L3, VerificationSnippet, execute_tier_distillation_cycle,
    fetch_web_verifications,
};

/// Minimal snapshot of an open non-light project window exposed by the IDE host to ThoughtReverie.
#[derive(Clone, Debug)]
pub struct ReverieOpenProject {
    pub root: PathBuf,
    pub trusted: bool,
    pub window_labels: Vec<String>,
}

/// Host abstraction implemented by `ide_host::Host` so `ide-reverie` compiles independently.
pub trait ReverieHost: Send + Sync + 'static {
    fn data_dir(&self) -> &Path;
    fn runtime(&self) -> &tokio::runtime::Handle;
    fn reverie(&self) -> &Arc<ReverieService>;
    fn get_secret(&self, key: &str) -> Option<String>;
    fn set_secret(&self, key: &str, value: &str) -> IdeResult<()>;
    fn delete_secret(&self, key: &str);
    fn gateway(&self) -> &Arc<ide_gateway::GatewayService>;
    fn agent_dispatcher(&self) -> &Arc<ide_agent::AgentDispatcher>;
    fn wiki(&self) -> &ide_store::wiki::WikiRepo;
    fn agent_context(&self) -> &ide_store::agent_context::AgentContextRepo;
    fn is_path_trusted(&self, path: &Path) -> bool;
    fn open_projects(&self) -> Vec<ReverieOpenProject>;
    fn project_root_for_window(&self, window: &str) -> Option<PathBuf>;
    fn notify_reverie_changed(&self);
    fn notify_memory_changed(&self);
    fn notify_wiki_space_changed(&self, space: &str);
}

pub(crate) async fn run_blocking<T, F>(host: &dyn ReverieHost, f: F) -> IdeResult<T>
where
    T: Send + 'static,
    F: FnOnce() -> IdeResult<T> + Send + 'static,
{
    host.runtime()
        .spawn_blocking(f)
        .await
        .map_err(|e| IdeError::internal(e.to_string()))?
}
use ide_agent::{
    AgentConfigChoice, AgentEntry, AgentPrompt, AgentProvider, AgentStatus, Isolation, MemoryOrigin, MemorySaveMeta,
    MemorySourceRef, MemoryTier, NewAgentTask,
};
use ide_agent::memory::MemoryStore;
use ide_core::error::ErrorKind;
use ide_core::{IdeError, IdeResult};
use ide_gateway::{ChatReasoningOptions, DirectChatEndpoint, GatewayProxyConfig, ModelProtocol};
use ide_store::kv::KvRepo;
use ide_store::sessions::{CrossProjectTaskRow, list_recent_unarchived_tasks};
use ide_store::wiki::{PAGE_KINDS, WikiPageInput};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use specta::Type;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub const AGENT_ID: &str = "thought-reverie";
const AUTHOR_WIKI: &str = "llm:thought-reverie";
pub const SECRET_API_KEY: &str = "thought-reverie.custom-api-key";
const KV_NAMESPACE: &str = "reverie";
const KV_DETAIL_NAMESPACE: &str = "reverie_detail";
const KV_CONFIG_KEY: &str = "config";
const KV_HISTORY_KEY: &str = "history";
const KV_WATERMARKS_KEY: &str = "watermarks";
const MAX_HISTORY_RUNS: usize = 50;
const SCHEDULER_TICK_SECS: u64 = 30;
const MAX_TOTAL_PROMPT_CHARS: usize = 36_000;
const MAX_SOURCE_EXCERPT_CHARS: usize = 2_400;
const MAX_PROMPT_PREVIEW_CHARS: usize = 24_000;
const MAX_RAW_OUTPUT_CHARS: usize = 24_000;
const MAX_NEW_TURN_CHARS: usize = 900;
const MAX_CONTEXT_TURN_CHARS: usize = 450;
const MAX_PRE_WATERMARK_CONTEXT_TURNS: usize = 2;
const MAX_MEMORY_COMPARISON_CHARS: usize = 8_000;
const MAX_WIKI_COMPARISON_CHARS: usize = 8_000;
const MAX_COMPARISON_SNIPPET_CHARS: usize = 280;
const MAX_PRESUMMARY_SESSION_CHARS: usize = 14_000;
const MAX_PRESUMMARY_BATCH_CHARS: usize = 24_000;
const MAX_PRESUMMARY_BATCHES: usize = 2;
const MAX_MIDDLE_TURN_NOTES: usize = 6;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum ReverieModelMode {
    #[default]
    Gateway,
    Custom,
    AgentProxy,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum ReverieScope {
    #[default]
    AllProjects,
    CurrentProject,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum ReverieWikiTarget {
    #[default]
    Auto,
    Project,
    Global,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum ReveriePhase {
    #[default]
    Idle,
    Scanning,
    Comparing,
    Meditating,
    Consolidating,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum ReverieRunStatus {
    Running,
    Succeeded,
    Skipped,
    Failed,
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum ReverieTrigger {
    Manual,
    Scheduled,
    DryRun,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase", default)]
pub struct ReverieConfig {
    pub enabled: bool,
    pub interval_minutes: u32,
    pub only_when_idle: bool,
    pub min_new_messages: u32,
    pub model_mode: ReverieModelMode,
    /// `"route:<id>"`, `"<provider_id>/<model_id>"`, or `""` for auto-selection.
    pub gateway_target: String,
    /// Existing coding agent provider id when `model_mode == AgentProxy` (e.g. `"claude"`,
    /// `"codex"`, `"gemini"`, `"thought-agent"`, or `""` to auto-select the first installed agent).
    pub proxy_agent_id: String,
    /// Optional model override passed to the proxied agent (`""` uses the agent's default model).
    pub proxy_agent_model: String,
    pub custom_protocol: ModelProtocol,
    pub custom_base_url: String,
    pub custom_model: String,
    pub has_custom_api_key: bool,
    /// L1 reasoning effort (`auto`, `low`, `medium`, `high`, `xhigh`).
    #[serde(default = "default_l1_reasoning_effort")]
    pub reasoning_effort: ReverieReasoningEffort,
    /// Optional L1 extended thinking token budget (`0` = provider default).
    #[serde(default)]
    pub thinking_budget_tokens: u32,
    pub temperature: f32,
    pub max_output_tokens: u32,
    pub lookback_hours: u32,
    pub scope: ReverieScope,
    pub max_sessions_per_run: u32,
    pub max_chars_per_session: u32,
    pub include_memory_comparison: bool,
    pub include_wiki_comparison: bool,
    pub update_memory: bool,
    pub update_wiki: bool,
    pub max_memory_updates_per_run: u32,
    pub max_wiki_updates_per_run: u32,
    pub wiki_target_space: ReverieWikiTarget,
    pub custom_instructions: String,
    /// Independent network proxy override for ThoughtReverie's LLM calls & web verification.
    #[serde(default)]
    pub proxy: GatewayProxyConfig,
    /// Independent L1 -> L2 pattern synthesis & cross-verification task configuration.
    #[serde(default = "ReverieLayerConfig::default_l2")]
    pub l2_layer: ReverieLayerConfig,
    /// Independent L2 -> L3 deep principle & anti-overfitting distillation task configuration.
    #[serde(default = "ReverieLayerConfig::default_l3")]
    pub l3_layer: ReverieLayerConfig,
}

fn default_l1_reasoning_effort() -> ReverieReasoningEffort {
    ReverieReasoningEffort::Low
}

impl Default for ReverieConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            interval_minutes: 60,
            only_when_idle: true,
            min_new_messages: 4,
            model_mode: ReverieModelMode::Gateway,
            gateway_target: String::new(),
            proxy_agent_id: String::new(),
            proxy_agent_model: String::new(),
            custom_protocol: ModelProtocol::OpenAi,
            custom_base_url: "https://api.openai.com/v1".into(),
            custom_model: "gpt-4o-mini".into(),
            has_custom_api_key: false,
            reasoning_effort: ReverieReasoningEffort::Low,
            thinking_budget_tokens: 0,
            temperature: 0.2,
            max_output_tokens: 4096,
            lookback_hours: 24,
            scope: ReverieScope::AllProjects,
            max_sessions_per_run: 8,
            max_chars_per_session: 4000,
            include_memory_comparison: true,
            include_wiki_comparison: true,
            update_memory: true,
            update_wiki: true,
            max_memory_updates_per_run: 8,
            max_wiki_updates_per_run: 4,
            wiki_target_space: ReverieWikiTarget::Auto,
            custom_instructions: String::new(),
            proxy: GatewayProxyConfig::default(),
            l2_layer: ReverieLayerConfig::default_l2(),
            l3_layer: ReverieLayerConfig::default_l3(),
        }
    }
}

impl ReverieConfig {
    pub fn sanitized(mut self) -> Self {
        self.interval_minutes = self.interval_minutes.clamp(5, 10_080);
        self.min_new_messages = self.min_new_messages.clamp(0, 500);
        self.gateway_target = self.gateway_target.trim().to_owned();
        self.proxy = self.proxy.sanitized();
        self.proxy_agent_id = self.proxy_agent_id.trim().to_owned();
        if self.proxy_agent_id.eq_ignore_ascii_case(AGENT_ID) {
            self.proxy_agent_id.clear();
        }
        self.proxy_agent_model = self.proxy_agent_model.trim().to_owned();
        self.custom_base_url = self.custom_base_url.trim().trim_end_matches('/').to_owned();
        self.custom_model = self.custom_model.trim().to_owned();
        self.thinking_budget_tokens = self.thinking_budget_tokens.min(32_768);
        self.temperature = if self.temperature.is_finite() { self.temperature.clamp(0.0, 1.5) } else { 0.2 };
        self.max_output_tokens = self.max_output_tokens.clamp(512, 32_768);
        self.lookback_hours = self.lookback_hours.clamp(1, 720);
        self.max_sessions_per_run = self.max_sessions_per_run.clamp(1, 50);
        self.max_chars_per_session = self.max_chars_per_session.clamp(1000, 32_000);
        self.max_memory_updates_per_run = self.max_memory_updates_per_run.clamp(1, 30);
        self.max_wiki_updates_per_run = self.max_wiki_updates_per_run.clamp(1, 15);
        self.custom_instructions = self.custom_instructions.trim().chars().take(4000).collect();
        self.l2_layer = self.l2_layer.sanitized();
        self.l3_layer = self.l3_layer.sanitized();
        self
    }

    pub fn l1_reasoning_options(&self) -> ChatReasoningOptions {
        ChatReasoningOptions {
            effort: self.reasoning_effort.as_api_str().map(str::to_owned),
            thinking_budget_tokens: (self.thinking_budget_tokens >= 1024).then_some(self.thinking_budget_tokens),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ReverieMemoryChange {
    pub action: String,
    pub scope: String,
    pub project_key: String,
    pub project_name: String,
    pub key: String,
    #[serde(default)]
    pub tier: ReverieTier,
    pub question: String,
    pub answer: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub confidence: Option<f64>,
    #[serde(default)]
    pub evidence_count: Option<u32>,
    #[serde(default)]
    pub generalizability: String,
    #[serde(default)]
    pub parent_keys: Vec<String>,
    #[serde(default)]
    pub source_refs_count: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ReverieWikiChange {
    pub action: String,
    pub space: String,
    #[serde(default)]
    pub page_id: Option<String>,
    pub title: String,
    pub kind: String,
    pub summary: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub op_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ReverieContextSource {
    /// Open IDE window label(s) currently showing this project (e.g. `["main"]`),
    /// or empty if scanned from a closed/historical project.
    #[serde(default)]
    pub window_labels: Vec<String>,
    pub project_key: String,
    pub project_name: String,
    #[serde(default)]
    pub project_root: Option<String>,
    /// Agent provider id (e.g. `claude`, `codex`, `thought-agent`, `cursor`, `nova`).
    pub provider: String,
    pub task_id: String,
    pub task_title: String,
    pub message_count: u32,
    pub new_message_count: u32,
    pub updated_ms: f64,
    /// Conversation excerpt actually supplied to the meditation prompt.
    #[serde(default)]
    pub context_excerpt: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ReverieComparedMemory {
    pub key: String,
    pub scope: String,
    pub project_name: String,
    pub origin: String,
    pub author: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ReverieComparedWiki {
    pub space: String,
    pub page_id: String,
    pub title: String,
    pub kind: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ReverieExecutionStep {
    pub id: String,
    pub phase: ReveriePhase,
    /// Step kind: `"scan"`, `"compare_memory"`, `"compare_wiki"`, `"llm_meditate"`, `"apply_memory"`, `"apply_wiki"`.
    pub kind: String,
    pub title: String,
    /// `"running"`, `"completed"`, `"skipped"`, or `"failed"`.
    pub status: String,
    pub started_ms: f64,
    pub duration_ms: u64,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub detail: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ReverieRunRecord {
    pub id: String,
    #[serde(default)]
    pub tier: ReverieTier,
    pub trigger: ReverieTrigger,
    pub status: ReverieRunStatus,
    pub started_ms: f64,
    #[serde(default)]
    pub finished_ms: Option<f64>,
    pub duration_ms: u64,
    #[serde(default)]
    pub model_used: Option<String>,
    /// Window label that triggered this run (`None` for background scheduled runs).
    #[serde(default)]
    pub origin_window: Option<String>,
    /// Project name of the triggering window (`None` for background scheduled runs).
    #[serde(default)]
    pub origin_project_name: Option<String>,
    /// Distinct project names whose agent conversations contributed to this run.
    #[serde(default)]
    pub source_projects: Vec<String>,
    /// Distinct agent providers whose conversations contributed to this run.
    #[serde(default)]
    pub source_agents: Vec<String>,
    pub sessions_scanned: u32,
    pub messages_scanned: u32,
    pub new_messages_count: u32,
    pub memories_compared: u32,
    pub wiki_pages_compared: u32,
    pub memory_upserted: u32,
    pub memory_deleted: u32,
    pub wiki_created: u32,
    pub wiki_updated: u32,
    #[serde(default)]
    pub input_tokens: Option<u64>,
    #[serde(default)]
    pub output_tokens: Option<u64>,
    #[serde(default)]
    pub reflection: Option<String>,
    #[serde(default)]
    pub hot_topics: Vec<String>,
    #[serde(default)]
    pub applied_memories: Vec<ReverieMemoryChange>,
    #[serde(default)]
    pub applied_wiki: Vec<ReverieWikiChange>,
    #[serde(default)]
    pub error: Option<String>,
}

/// Full execution trace, window/project provenance, and scanned agent context excerpts for one meditation run.
#[derive(Clone, Debug, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ReverieRunDetail {
    pub run: ReverieRunRecord,
    #[serde(default)]
    pub origin_window: Option<String>,
    #[serde(default)]
    pub origin_project_name: Option<String>,
    #[serde(default)]
    pub origin_project_root: Option<String>,
    pub scope: ReverieScope,
    #[serde(default)]
    pub sources: Vec<ReverieContextSource>,
    #[serde(default)]
    pub compared_memories: Vec<ReverieComparedMemory>,
    #[serde(default)]
    pub compared_wiki: Vec<ReverieComparedWiki>,
    #[serde(default)]
    pub steps: Vec<ReverieExecutionStep>,
    #[serde(default)]
    pub prompt_preview: Option<String>,
    #[serde(default)]
    pub raw_model_output: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ReverieStatus {
    pub running: bool,
    pub phase: ReveriePhase,
    #[serde(default)]
    pub phase_detail: Option<String>,
    #[serde(default)]
    pub active_run_id: Option<String>,
    #[serde(default)]
    pub active_tier: Option<ReverieTier>,
    #[serde(default)]
    pub last_run_ms: Option<f64>,
    #[serde(default)]
    pub next_run_ms: Option<f64>,
    #[serde(default)]
    pub l1_next_run_ms: Option<f64>,
    #[serde(default)]
    pub l2_next_run_ms: Option<f64>,
    #[serde(default)]
    pub l3_next_run_ms: Option<f64>,
    pub total_runs: u32,
    pub successful_runs: u32,
    pub total_memories_distilled: u32,
    pub total_wiki_updates: u32,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ReverieSnapshot {
    pub config: ReverieConfig,
    pub status: ReverieStatus,
    pub history: Vec<ReverieRunRecord>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ReverieConnectionTest {
    pub ok: bool,
    pub model_used: String,
    pub latency_ms: u64,
    pub reply: String,
}

struct RuntimeState {
    config: ReverieConfig,
    history: Vec<ReverieRunRecord>,
    /// `project_key::task_id` -> last scanned `updated_ms` watermark.
    watermarks: HashMap<String, f64>,
    running: bool,
    phase: ReveriePhase,
    phase_detail: Option<String>,
    active_run_id: Option<String>,
    active_tier: Option<ReverieTier>,
    active_detail: Option<ReverieRunDetail>,
    active_cancel: Option<CancellationToken>,
    last_schedule_attempt_ms: Option<f64>,
    last_schedule_attempt_by_tier: HashMap<ReverieTier, f64>,
}

pub struct ReverieService {
    data_dir: PathBuf,
    state: Mutex<RuntimeState>,
    wake: Notify,
    shutdown: CancellationToken,
}

impl ReverieService {
    pub fn new(data_dir: PathBuf, has_api_key: bool) -> Self {
        let kv = KvRepo::new(ide_store::app_store(&data_dir));
        let mut config = kv
            .get(KV_NAMESPACE, KV_CONFIG_KEY)
            .ok()
            .flatten()
            .and_then(|v| serde_json::from_value::<ReverieConfig>(v).ok())
            .unwrap_or_default()
            .sanitized();
        config.has_custom_api_key = has_api_key;

        let mut history: Vec<ReverieRunRecord> = kv
            .get(KV_NAMESPACE, KV_HISTORY_KEY)
            .ok()
            .flatten()
            .and_then(|v| serde_json::from_value::<Vec<ReverieRunRecord>>(v).ok())
            .unwrap_or_default();
        // Any run interrupted by a crash/restart is settled as Cancelled.
        for run in &mut history {
            if run.status == ReverieRunStatus::Running {
                run.status = ReverieRunStatus::Cancelled;
                run.error.get_or_insert_with(|| "Interrupted by IDE restart".into());
            }
        }
        history.truncate(MAX_HISTORY_RUNS);

        let watermarks: HashMap<String, f64> = kv
            .get(KV_NAMESPACE, KV_WATERMARKS_KEY)
            .ok()
            .flatten()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();

        Self {
            data_dir,
            state: Mutex::new(RuntimeState {
                config,
                history,
                watermarks,
                running: false,
                phase: ReveriePhase::Idle,
                phase_detail: None,
                active_run_id: None,
                active_tier: None,
                active_detail: None,
                active_cancel: None,
                last_schedule_attempt_ms: None,
                last_schedule_attempt_by_tier: HashMap::new(),
            }),
            wake: Notify::new(),
            shutdown: CancellationToken::new(),
        }
    }

    /// Starts the background meditation scheduler tied weakly to `host`.
    pub fn start<H: ReverieHost>(host: &Arc<H>) {
        let weak = Arc::downgrade(host);
        host.runtime().spawn(async move {
            loop {
                let Some(host) = weak.upgrade() else {
                    break;
                };
                if host.reverie().shutdown.is_cancelled() {
                    break;
                }
                if let Some(tier) = host.reverie().due_scheduled_tier(host.as_ref()) {
                    let _ = host
                        .reverie()
                        .run_cycle_for_tier(&host, None, ReverieTrigger::Scheduled, tier)
                        .await;
                }
                let wake = host.reverie().wake.notified();
                let cancel = host.reverie().shutdown.cancelled();
                tokio::select! {
                    _ = cancel => break,
                    _ = wake => {}
                    _ = tokio::time::sleep(Duration::from_secs(SCHEDULER_TICK_SECS)) => {}
                }
            }
        });
    }

    pub fn shutdown(&self) {
        self.shutdown.cancel();
        if let Some(cancel) = self.state.lock().active_cancel.clone() {
            cancel.cancel();
        }
        self.wake.notify_waiters();
    }

    pub fn snapshot(&self, host: &dyn ReverieHost) -> ReverieSnapshot {
        let has_key = host.get_secret(SECRET_API_KEY).is_some_and(|k| !k.trim().is_empty());
        let has_l2_key = host.get_secret(SECRET_API_KEY_L2).is_some_and(|k| !k.trim().is_empty());
        let has_l3_key = host.get_secret(SECRET_API_KEY_L3).is_some_and(|k| !k.trim().is_empty());
        let mut state = self.state.lock();
        state.config.has_custom_api_key = has_key;
        state.config.l2_layer.has_custom_api_key = has_l2_key;
        state.config.l3_layer.has_custom_api_key = has_l3_key;
        let status = build_status(&state);
        ReverieSnapshot { config: state.config.clone(), status, history: state.history.clone() }
    }

    pub fn save_config(
        &self,
        host: &dyn ReverieHost,
        config: ReverieConfig,
        custom_api_key: Option<String>,
    ) -> IdeResult<ReverieSnapshot> {
        self.save_config_with_tier_keys(host, config, custom_api_key, None, None)
    }

    pub fn save_config_with_tier_keys(
        &self,
        host: &dyn ReverieHost,
        config: ReverieConfig,
        custom_api_key: Option<String>,
        l2_custom_api_key: Option<String>,
        l3_custom_api_key: Option<String>,
    ) -> IdeResult<ReverieSnapshot> {
        let mut sanitized = config.sanitized();
        sanitized.proxy.validate()?;
        let update_secret = |secret_name: &str, incoming: Option<String>| -> IdeResult<bool> {
            match incoming {
                Some(raw_key) => {
                    let trimmed = raw_key.trim();
                    if trimmed.is_empty() {
                        host.delete_secret(secret_name);
                        Ok(false)
                    } else {
                        host.set_secret(secret_name, trimmed)?;
                        Ok(true)
                    }
                }
                None => Ok(host.get_secret(secret_name).is_some_and(|k| !k.trim().is_empty())),
            }
        };
        sanitized.has_custom_api_key = update_secret(SECRET_API_KEY, custom_api_key)?;
        sanitized.l2_layer.has_custom_api_key = update_secret(SECRET_API_KEY_L2, l2_custom_api_key)?;
        sanitized.l3_layer.has_custom_api_key = update_secret(SECRET_API_KEY_L3, l3_custom_api_key)?;

        let kv = KvRepo::new(ide_store::app_store(&self.data_dir));
        let json = serde_json::to_value(&sanitized).map_err(|e| IdeError::internal(e.to_string()))?;
        kv.put(KV_NAMESPACE, KV_CONFIG_KEY, Some(&json))?;

        let snapshot = {
            let mut state = self.state.lock();
            state.config = sanitized;
            let status = build_status(&state);
            ReverieSnapshot { config: state.config.clone(), status, history: state.history.clone() }
        };
        self.wake.notify_waiters();
        host.notify_reverie_changed();
        Ok(snapshot)
    }

    pub fn cancel_active(&self, host: &dyn ReverieHost) -> bool {
        let cancel = self.state.lock().active_cancel.clone();
        if let Some(token) = cancel {
            token.cancel();
            host.notify_reverie_changed();
            true
        } else {
            false
        }
    }

    pub fn clear_history(&self, host: &dyn ReverieHost) -> IdeResult<ReverieSnapshot> {
        let cleared_ids: Vec<String> = {
            let state = self.state.lock();
            state
                .history
                .iter()
                .filter(|r| r.status != ReverieRunStatus::Running)
                .map(|r| r.id.clone())
                .collect()
        };
        let kv = KvRepo::new(ide_store::app_store(&self.data_dir));
        kv.put(KV_NAMESPACE, KV_HISTORY_KEY, Some(&serde_json::json!([])))?;
        for id in cleared_ids {
            let _ = kv.put(KV_DETAIL_NAMESPACE, &id, None);
        }
        let snapshot = {
            let mut state = self.state.lock();
            state.history.retain(|r| r.status == ReverieRunStatus::Running);
            let status = build_status(&state);
            ReverieSnapshot { config: state.config.clone(), status, history: state.history.clone() }
        };
        host.notify_reverie_changed();
        Ok(snapshot)
    }

    /// Returns detailed execution trace and context provenance for `run_id` (live or persisted).
    pub fn run_detail(&self, run_id: &str) -> IdeResult<ReverieRunDetail> {
        {
            let state = self.state.lock();
            if let Some(active) = state.active_detail.as_ref()
                && active.run.id == run_id
            {
                return Ok(active.clone());
            }
        }
        let kv = KvRepo::new(ide_store::app_store(&self.data_dir));
        if let Ok(Some(val)) = kv.get(KV_DETAIL_NAMESPACE, run_id)
            && let Ok(detail) = serde_json::from_value::<ReverieRunDetail>(val)
        {
            return Ok(detail);
        }
        // Fallback for historical runs recorded before execution details were persisted.
        let state = self.state.lock();
        if let Some(run) = state.history.iter().find(|r| r.id == run_id).cloned() {
            return Ok(synthesize_legacy_detail(run, state.config.scope));
        }
        Err(IdeError::not_found(format!("ThoughtReverie run `{run_id}` not found")))
    }

    pub async fn test_connection(
        &self,
        host: &dyn ReverieHost,
        calling_window: Option<&str>,
        override_config: Option<ReverieConfig>,
        override_api_key: Option<String>,
    ) -> IdeResult<ReverieConnectionTest> {
        self.test_connection_for_tier(host, calling_window, override_config, override_api_key, ReverieTier::L1).await
    }

    pub async fn test_connection_for_tier(
        &self,
        host: &dyn ReverieHost,
        calling_window: Option<&str>,
        override_config: Option<ReverieConfig>,
        override_api_key: Option<String>,
        tier: ReverieTier,
    ) -> IdeResult<ReverieConnectionTest> {
        let base_cfg = match override_config {
            Some(c) => c.sanitized(),
            None => self.state.lock().config.clone(),
        };
        base_cfg.proxy.validate()?;
        let (cfg, secret_name) = match tier {
            ReverieTier::L1 => (base_cfg, SECRET_API_KEY),
            ReverieTier::L2 => (base_cfg.l2_layer.to_transport_config(&base_cfg), SECRET_API_KEY_L2),
            ReverieTier::L3 => (base_cfg.l3_layer.to_transport_config(&base_cfg), SECRET_API_KEY_L3),
        };
        let api_key = match override_api_key {
            Some(k) if !k.trim().is_empty() => Some(k.trim().to_owned()),
            Some(_) => None,
            None => host
                .get_secret(secret_name)
                .filter(|k| !k.trim().is_empty())
                .or_else(|| host.get_secret(SECRET_API_KEY)),
        };
        let cancel = CancellationToken::new();
        let response = call_meditation_model(
            host,
            calling_window,
            &cfg,
            api_key,
            "You are ThoughtReverie, a background meditation and knowledge consolidation agent. Reply briefly with OK.",
            "Connection check: reply with one short confirmation sentence.",
            128,
            90,
            &cancel,
        )
        .await?;
        Ok(ReverieConnectionTest {
            ok: true,
            model_used: response.model_used,
            latency_ms: response.latency_ms,
            reply: response.text.trim().chars().take(240).collect(),
        })
    }

    /// Executes one full L1 meditation cycle (manual, scheduled, or dry-run preview).
    pub async fn run_cycle<H: ReverieHost>(
        &self,
        host: &Arc<H>,
        calling_window: Option<&str>,
        trigger: ReverieTrigger,
    ) -> IdeResult<ReverieRunRecord> {
        self.run_cycle_for_tier(host, calling_window, trigger, ReverieTier::L1).await
    }

    /// Executes one meditation or distillation cycle for the specified tier (`L1`, `L2`, or `L3`).
    pub async fn run_cycle_for_tier<H: ReverieHost>(
        &self,
        host: &Arc<H>,
        calling_window: Option<&str>,
        trigger: ReverieTrigger,
        tier: ReverieTier,
    ) -> IdeResult<ReverieRunRecord> {
        let run_id = Uuid::new_v4().to_string();
        let started_ms = now_ms();
        let cancel = CancellationToken::new();

        let (config, watermarks) = {
            let mut state = self.state.lock();
            if state.running {
                return Err(IdeError::invalid("ThoughtReverie is already meditating"));
            }
            state.running = true;
            state.phase = ReveriePhase::Scanning;
            state.phase_detail = Some(match tier {
                ReverieTier::L1 => "Scanning recent unarchived agent conversations…".into(),
                ReverieTier::L2 => "Scanning L1 memories for L2 pattern synthesis…".into(),
                ReverieTier::L3 => "Scanning L2 patterns for L3 principle distillation…".into(),
            });
            state.active_run_id = Some(run_id.clone());
            state.active_tier = Some(tier);
            state.active_cancel = Some(cancel.clone());
            if trigger == ReverieTrigger::Scheduled {
                if tier == ReverieTier::L1 {
                    state.last_schedule_attempt_ms = Some(started_ms);
                }
                state.last_schedule_attempt_by_tier.insert(tier, started_ms);
            }
            (state.config.clone(), state.watermarks.clone())
        };
        host.notify_reverie_changed();

        let active_project_root = calling_window.and_then(|w| host.project_root_for_window(w));
        let origin_window = calling_window.map(str::to_owned);
        let origin_project_root = active_project_root.as_ref().map(|p| p.to_string_lossy().into_owned());
        let origin_project_name = active_project_root.as_ref().map(|p| project_display_name(p));

        let initial_record = ReverieRunRecord {
            id: run_id.clone(),
            tier,
            trigger,
            status: ReverieRunStatus::Running,
            started_ms,
            finished_ms: None,
            duration_ms: 0,
            model_used: None,
            origin_window: origin_window.clone(),
            origin_project_name: origin_project_name.clone(),
            source_projects: Vec::new(),
            source_agents: Vec::new(),
            sessions_scanned: 0,
            messages_scanned: 0,
            new_messages_count: 0,
            memories_compared: 0,
            wiki_pages_compared: 0,
            memory_upserted: 0,
            memory_deleted: 0,
            wiki_created: 0,
            wiki_updated: 0,
            input_tokens: None,
            output_tokens: None,
            reflection: None,
            hot_topics: Vec::new(),
            applied_memories: Vec::new(),
            applied_wiki: Vec::new(),
            error: None,
        };
        let initial_detail = ReverieRunDetail {
            run: initial_record,
            origin_window: origin_window.clone(),
            origin_project_name: origin_project_name.clone(),
            origin_project_root: origin_project_root.clone(),
            scope: config.scope,
            sources: Vec::new(),
            compared_memories: Vec::new(),
            compared_wiki: Vec::new(),
            steps: Vec::new(),
            prompt_preview: None,
            raw_model_output: None,
        };
        {
            let mut state = self.state.lock();
            state.active_detail = Some(initial_detail.clone());
        }
        host.notify_reverie_changed();

        let live_detail = Arc::new(Mutex::new(initial_detail));
        let outcome = match tier {
            ReverieTier::L1 => {
                execute_dream_cycle(
                    host,
                    &run_id,
                    started_ms,
                    trigger,
                    &config,
                    &watermarks,
                    active_project_root.as_deref(),
                    origin_window.as_deref(),
                    origin_project_name.as_deref(),
                    origin_project_root.as_deref(),
                    &live_detail,
                    &cancel,
                    |phase, detail| {
                        self.set_phase(host.as_ref(), phase, detail, Some(&live_detail));
                    },
                )
                .await
            }
            ReverieTier::L2 => {
                execute_tier_distillation_cycle(
                    host,
                    ReverieTier::L2,
                    &run_id,
                    started_ms,
                    trigger,
                    &config,
                    &config.l2_layer,
                    active_project_root.as_deref(),
                    origin_window.as_deref(),
                    origin_project_name.as_deref(),
                    origin_project_root.as_deref(),
                    &live_detail,
                    &cancel,
                    |phase, detail| {
                        self.set_phase(host.as_ref(), phase, detail, Some(&live_detail));
                    },
                )
                .await
                .map(|(rec, det)| (rec, det, None))
            }
            ReverieTier::L3 => {
                execute_tier_distillation_cycle(
                    host,
                    ReverieTier::L3,
                    &run_id,
                    started_ms,
                    trigger,
                    &config,
                    &config.l3_layer,
                    active_project_root.as_deref(),
                    origin_window.as_deref(),
                    origin_project_name.as_deref(),
                    origin_project_root.as_deref(),
                    &live_detail,
                    &cancel,
                    |phase, detail| {
                        self.set_phase(host.as_ref(), phase, detail, Some(&live_detail));
                    },
                )
                .await
                .map(|(rec, det)| (rec, det, None))
            }
        };

        let (record, final_detail, updated_watermarks) = match outcome {
            Ok((rec, det, next_wm)) => (rec, det, next_wm),
            Err(err) => {
                let status = if err.kind == ErrorKind::Cancelled || cancel.is_cancelled() {
                    ReverieRunStatus::Cancelled
                } else {
                    ReverieRunStatus::Failed
                };
                let finished = now_ms();
                let mut detail = live_detail.lock().clone();
                let duration_ms = (finished - started_ms).max(0.0) as u64;
                if let Some(last) = detail.steps.last_mut()
                    && last.status == "running"
                {
                    last.status = if status == ReverieRunStatus::Cancelled { "skipped".into() } else { "failed".into() };
                    last.duration_ms = (finished - last.started_ms).max(0.0) as u64;
                    last.summary = err.message.clone();
                } else {
                    detail.steps.push(ReverieExecutionStep {
                        id: format!("step-{}", detail.steps.len() + 1),
                        phase: ReveriePhase::Idle,
                        kind: "error".into(),
                        title: if status == ReverieRunStatus::Cancelled {
                            "Meditation cancelled".into()
                        } else {
                            "Meditation failed".into()
                        },
                        status: if status == ReverieRunStatus::Cancelled { "skipped".into() } else { "failed".into() },
                        started_ms: finished,
                        duration_ms: 0,
                        summary: err.message.clone(),
                        detail: None,
                    });
                }
                let rec = ReverieRunRecord {
                    id: run_id.clone(),
                    tier,
                    trigger,
                    status,
                    started_ms,
                    finished_ms: Some(finished),
                    duration_ms,
                    model_used: detail.run.model_used.clone(),
                    origin_window: origin_window.clone(),
                    origin_project_name: origin_project_name.clone(),
                    source_projects: distinct_source_projects(&detail.sources),
                    source_agents: distinct_source_agents(&detail.sources),
                    sessions_scanned: detail.sources.len() as u32,
                    messages_scanned: detail.run.messages_scanned,
                    new_messages_count: detail.run.new_messages_count,
                    memories_compared: detail.compared_memories.len() as u32,
                    wiki_pages_compared: detail.compared_wiki.len() as u32,
                    memory_upserted: 0,
                    memory_deleted: 0,
                    wiki_created: 0,
                    wiki_updated: 0,
                    input_tokens: detail.run.input_tokens,
                    output_tokens: detail.run.output_tokens,
                    reflection: detail.run.reflection.clone(),
                    hot_topics: detail.run.hot_topics.clone(),
                    applied_memories: Vec::new(),
                    applied_wiki: Vec::new(),
                    error: Some(err.message),
                };
                detail.run = rec.clone();
                (rec, detail, None)
            }
        };

        let (history_to_save, wm_to_save, pruned_ids) = {
            let mut state = self.state.lock();
            state.running = false;
            state.phase = ReveriePhase::Idle;
            state.phase_detail = None;
            state.active_run_id = None;
            state.active_tier = None;
            state.active_detail = None;
            state.active_cancel = None;
            state.history.insert(0, record.clone());
            let mut pruned = Vec::new();
            if state.history.len() > MAX_HISTORY_RUNS {
                for old in state.history.drain(MAX_HISTORY_RUNS..) {
                    pruned.push(old.id);
                }
            }
            if let Some(next_wm) = updated_watermarks {
                state.watermarks.extend(next_wm);
                // Keep watermarks bounded to recent 500 tasks.
                if state.watermarks.len() > 500 {
                    let mut pairs: Vec<(String, f64)> = state.watermarks.drain().collect();
                    pairs.sort_by(|a, b| b.1.total_cmp(&a.1));
                    pairs.truncate(500);
                    state.watermarks = pairs.into_iter().collect();
                }
            }
            (state.history.clone(), state.watermarks.clone(), pruned)
        };

        let data_dir = self.data_dir.clone();
        let detail_id = record.id.clone();
        let _ = run_blocking(host.as_ref(), move || {
                let kv = KvRepo::new(ide_store::app_store(&data_dir));
                if let Ok(hist_json) = serde_json::to_value(&history_to_save) {
                    let _ = kv.put(KV_NAMESPACE, KV_HISTORY_KEY, Some(&hist_json));
                }
                if let Ok(wm_json) = serde_json::to_value(&wm_to_save) {
                    let _ = kv.put(KV_NAMESPACE, KV_WATERMARKS_KEY, Some(&wm_json));
                }
                if let Ok(det_json) = serde_json::to_value(&final_detail) {
                    let _ = kv.put(KV_DETAIL_NAMESPACE, &detail_id, Some(&det_json));
                }
                for old_id in pruned_ids {
                    let _ = kv.put(KV_DETAIL_NAMESPACE, &old_id, None);
                }
                Ok(())
            })
            .await;

        host.notify_reverie_changed();
        Ok(record)
    }

    fn set_phase(
        &self,
        host: &dyn ReverieHost,
        phase: ReveriePhase,
        detail: impl Into<String>,
        live_detail: Option<&Arc<Mutex<ReverieRunDetail>>>,
    ) {
        {
            let mut state = self.state.lock();
            state.phase = phase;
            state.phase_detail = Some(detail.into());
            if let Some(live) = live_detail {
                state.active_detail = Some(live.lock().clone());
            }
        }
        host.notify_reverie_changed();
    }

    fn due_scheduled_tier(&self, host: &dyn ReverieHost) -> Option<ReverieTier> {
        let now = now_ms();
        let any_busy = host.agent_dispatcher().list_windows(None).iter().any(|w| w.busy_tasks > 0);
        let state = self.state.lock();
        if state.running {
            return None;
        }
        for tier in [ReverieTier::L1, ReverieTier::L2, ReverieTier::L3] {
            let (enabled, interval_ms, only_when_idle) = match tier {
                ReverieTier::L1 => (
                    state.config.enabled,
                    f64::from(state.config.interval_minutes) * 60_000.0,
                    state.config.only_when_idle,
                ),
                ReverieTier::L2 => (
                    state.config.l2_layer.enabled,
                    f64::from(state.config.l2_layer.interval_minutes) * 60_000.0,
                    state.config.l2_layer.only_when_idle,
                ),
                ReverieTier::L3 => (
                    state.config.l3_layer.enabled,
                    f64::from(state.config.l3_layer.interval_minutes) * 60_000.0,
                    state.config.l3_layer.only_when_idle,
                ),
            };
            if !enabled || (only_when_idle && any_busy) {
                continue;
            }
            let last_ms = tier_last_activity_ms(&state, tier);
            if let Some(last) = last_ms
                && now - last < interval_ms
            {
                continue;
            }
            return Some(tier);
        }
        None
    }
}

fn tier_last_activity_ms(state: &RuntimeState, tier: ReverieTier) -> Option<f64> {
    let last_hist = state
        .history
        .iter()
        .find(|r| r.tier == tier)
        .map(|r| r.finished_ms.unwrap_or(r.started_ms));
    let last_attempt = state
        .last_schedule_attempt_by_tier
        .get(&tier)
        .copied()
        .or_else(|| (tier == ReverieTier::L1).then_some(state.last_schedule_attempt_ms).flatten());
    last_hist.into_iter().chain(last_attempt).reduce(f64::max)
}

fn tier_next_run_ms(state: &RuntimeState, tier: ReverieTier) -> Option<f64> {
    let (enabled, interval_minutes) = match tier {
        ReverieTier::L1 => (state.config.enabled, state.config.interval_minutes),
        ReverieTier::L2 => (state.config.l2_layer.enabled, state.config.l2_layer.interval_minutes),
        ReverieTier::L3 => (state.config.l3_layer.enabled, state.config.l3_layer.interval_minutes),
    };
    if !enabled {
        return None;
    }
    let base = tier_last_activity_ms(state, tier).unwrap_or_else(now_ms);
    Some(base + f64::from(interval_minutes) * 60_000.0)
}

fn build_status(state: &RuntimeState) -> ReverieStatus {
    let last_run_ms = state.history.first().map(|r| r.finished_ms.unwrap_or(r.started_ms));
    let l1_next_run_ms = tier_next_run_ms(state, ReverieTier::L1);
    let l2_next_run_ms = tier_next_run_ms(state, ReverieTier::L2);
    let l3_next_run_ms = tier_next_run_ms(state, ReverieTier::L3);
    let next_run_ms = [l1_next_run_ms, l2_next_run_ms, l3_next_run_ms]
        .into_iter()
        .flatten()
        .reduce(f64::min);
    let mut successful_runs = 0u32;
    let mut total_memories_distilled = 0u32;
    let mut total_wiki_updates = 0u32;
    let mut total_input_tokens = 0u64;
    let mut total_output_tokens = 0u64;
    for r in &state.history {
        if r.status == ReverieRunStatus::Succeeded {
            successful_runs += 1;
        }
        if r.trigger != ReverieTrigger::DryRun {
            total_memories_distilled += r.memory_upserted;
            total_wiki_updates += r.wiki_created + r.wiki_updated;
        }
        total_input_tokens += r.input_tokens.unwrap_or(0);
        total_output_tokens += r.output_tokens.unwrap_or(0);
    }
    ReverieStatus {
        running: state.running,
        phase: state.phase,
        phase_detail: state.phase_detail.clone(),
        active_run_id: state.active_run_id.clone(),
        active_tier: state.active_tier,
        last_run_ms,
        next_run_ms,
        l1_next_run_ms,
        l2_next_run_ms,
        l3_next_run_ms,
        total_runs: state.history.len() as u32,
        successful_runs,
        total_memories_distilled,
        total_wiki_updates,
        total_input_tokens,
        total_output_tokens,
    }
}

#[derive(Clone, Debug)]
struct OpenProjectInfo {
    name: String,
    root: PathBuf,
    trusted: bool,
    window_labels: Vec<String>,
}

#[derive(Clone, Debug)]
struct ScannedProject {
    project_key: String,
    project_name: String,
    project_root: Option<PathBuf>,
    window_labels: Vec<String>,
    tech_stack: Vec<String>,
}

#[derive(Clone, Debug)]
struct ScannedSession {
    watermark_key: String,
    project_key: String,
    project_name: String,
    project_root: Option<String>,
    window_labels: Vec<String>,
    task_id: String,
    title: String,
    provider: String,
    updated_ms: f64,
    is_new_activity: bool,
    message_count: u32,
    new_message_count: u32,
    digest: String,
    /// Structured full-session transcript populated ONLY when local compression still exceeds
    /// `max_chars_per_session`, so Stage-1 LLM pre-summarization can distill it without losing
    /// middle-of-conversation details.
    oversized_transcript: Option<String>,
}

#[derive(Clone, Debug)]
struct TechStackResearchTopic {
    project_name: String,
    primary: String,
    companion: String,
    query: String,
    suggested_questions: Vec<String>,
}

#[derive(Clone, Debug)]
struct ComparisonContext {
    projects: BTreeMap<String, ScannedProject>,
    sessions: Vec<ScannedSession>,
    total_messages: u32,
    new_messages: u32,
    memories_section: String,
    memories_compared: u32,
    compared_memories: Vec<ReverieComparedMemory>,
    wiki_section: String,
    wiki_pages_compared: u32,
    compared_wiki: Vec<ReverieComparedWiki>,
    stack_topics: Vec<TechStackResearchTopic>,
    stack_references: Vec<VerificationSnippet>,
    next_watermarks: HashMap<String, f64>,
}

fn project_display_name(root: &Path) -> String {
    root.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| root.to_string_lossy().into_owned())
}

pub(crate) fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        text.to_owned()
    } else {
        let head: String = text.chars().take(max_chars).collect();
        format!("{head}\n… (truncated)")
    }
}

fn distinct_source_projects(sources: &[ReverieContextSource]) -> Vec<String> {
    let mut out = Vec::new();
    for s in sources {
        if !out.contains(&s.project_name) {
            out.push(s.project_name.clone());
        }
    }
    out
}

fn distinct_source_agents(sources: &[ReverieContextSource]) -> Vec<String> {
    let mut out = Vec::new();
    for s in sources {
        if !out.contains(&s.provider) {
            out.push(s.provider.clone());
        }
    }
    out
}

fn to_context_sources(sessions: &[ScannedSession]) -> Vec<ReverieContextSource> {
    sessions
        .iter()
        .map(|s| ReverieContextSource {
            window_labels: s.window_labels.clone(),
            project_key: s.project_key.clone(),
            project_name: s.project_name.clone(),
            project_root: s.project_root.clone(),
            provider: s.provider.clone(),
            task_id: s.task_id.clone(),
            task_title: s.title.clone(),
            message_count: s.message_count,
            new_message_count: s.new_message_count,
            updated_ms: s.updated_ms,
            context_excerpt: truncate_chars(&s.digest, MAX_SOURCE_EXCERPT_CHARS),
        })
        .collect()
}

fn format_scan_step_detail(sources: &[ReverieContextSource]) -> String {
    if sources.is_empty() {
        return "No trusted unarchived agent conversations matched the lookback window.".into();
    }
    let mut lines = Vec::with_capacity(sources.len());
    for s in sources {
        let win = if s.window_labels.is_empty() {
            "closed/historical".to_owned()
        } else {
            format!("window: {}", s.window_labels.join(", "))
        };
        let root = s.project_root.as_deref().unwrap_or(&s.project_key);
        lines.push(format!(
            "- [{} | {} ({})] agent={} · \"{}\" ({} msgs, {} new)",
            win, s.project_name, root, s.provider, s.task_title, s.message_count, s.new_message_count
        ));
    }
    lines.join("\n")
}

fn synthesize_legacy_detail(run: ReverieRunRecord, scope: ReverieScope) -> ReverieRunDetail {
    let mut steps = vec![ReverieExecutionStep {
        id: "legacy-summary".into(),
        phase: ReveriePhase::Consolidating,
        kind: "legacy_summary".into(),
        title: "Historical meditation summary".into(),
        status: match run.status {
            ReverieRunStatus::Succeeded => "completed".into(),
            ReverieRunStatus::Skipped | ReverieRunStatus::Cancelled => "skipped".into(),
            ReverieRunStatus::Failed => "failed".into(),
            ReverieRunStatus::Running => "running".into(),
        },
        started_ms: run.started_ms,
        duration_ms: run.duration_ms,
        summary: run
            .reflection
            .clone()
            .or_else(|| run.error.clone())
            .unwrap_or_else(|| {
                format!(
                    "Scanned {} chats ({} msgs), compared {} memories & {} wiki pages.",
                    run.sessions_scanned, run.messages_scanned, run.memories_compared, run.wiki_pages_compared
                )
            }),
        detail: Some(
            "This run was recorded before per-session execution trace persistence was enabled. Run a new meditation to capture window, agent, and context excerpts.".into(),
        ),
    }];
    if !run.applied_memories.is_empty() || !run.applied_wiki.is_empty() {
        steps.push(ReverieExecutionStep {
            id: "legacy-outputs".into(),
            phase: ReveriePhase::Consolidating,
            kind: "apply_memory".into(),
            title: format!(
                "Distilled {} Q&A memories and {} Wiki updates",
                run.applied_memories.len(),
                run.applied_wiki.len()
            ),
            status: "completed".into(),
            started_ms: run.finished_ms.unwrap_or(run.started_ms),
            duration_ms: 0,
            summary: format!(
                "{} upserted, {} removed; {} wiki created, {} updated",
                run.memory_upserted, run.memory_deleted, run.wiki_created, run.wiki_updated
            ),
            detail: None,
        });
    }
    ReverieRunDetail {
        origin_window: run.origin_window.clone(),
        origin_project_name: run.origin_project_name.clone(),
        origin_project_root: None,
        scope,
        sources: Vec::new(),
        compared_memories: Vec::new(),
        compared_wiki: Vec::new(),
        steps,
        prompt_preview: None,
        raw_model_output: None,
        run,
    }
}

#[allow(clippy::too_many_arguments)]
async fn execute_dream_cycle<H: ReverieHost>(
    host: &Arc<H>,
    run_id: &str,
    started_ms: f64,
    trigger: ReverieTrigger,
    config: &ReverieConfig,
    watermarks: &HashMap<String, f64>,
    active_project_root: Option<&Path>,
    origin_window: Option<&str>,
    origin_project_name: Option<&str>,
    origin_project_root: Option<&str>,
    live_detail: &Arc<Mutex<ReverieRunDetail>>,
    cancel: &CancellationToken,
    on_phase: impl Fn(ReveriePhase, String),
) -> IdeResult<(ReverieRunRecord, ReverieRunDetail, Option<HashMap<String, f64>>)> {
    if !config.update_memory && !config.update_wiki {
        return Err(IdeError::invalid(
            "Enable at least one consolidation target (Shared Memory or LLM Wiki) before meditating",
        ));
    }

    // 1. Scan recent unarchived agent conversations.
    let scan_started = now_ms();
    {
        let mut d = live_detail.lock();
        d.steps.push(ReverieExecutionStep {
            id: "scan".into(),
            phase: ReveriePhase::Scanning,
            kind: "scan".into(),
            title: "Scan recent unarchived agent conversations".into(),
            status: "running".into(),
            started_ms: scan_started,
            duration_ms: 0,
            summary: format!("Lookback {}h · scope {:?}", config.lookback_hours, config.scope),
            detail: None,
        });
    }
    on_phase(
        ReveriePhase::Scanning,
        "Scanning recent unarchived agent conversations…".into(),
    );

    let filter_project_key = match config.scope {
        ReverieScope::AllProjects => None,
        ReverieScope::CurrentProject => active_project_root.map(ide_store::project_key),
    };
    let since_ms = started_ms - f64::from(config.lookback_hours) * 3_600_000.0;
    let open_projects_map: HashMap<String, OpenProjectInfo> = host
        .open_projects()
        .into_iter()
        .map(|p| {
            let key = ide_store::project_key(&p.root);
            let name = project_display_name(&p.root);
            (
                key,
                OpenProjectInfo {
                    name,
                    root: p.root,
                    trusted: p.trusted,
                    window_labels: p.window_labels,
                },
            )
        })
        .collect();

    let scan_data_dir = host.data_dir().to_path_buf();
    let scan_config = config.clone();
    let scan_watermarks = watermarks.clone();
    let db_filter_key = filter_project_key.clone();
    let mut scanned_rows = run_blocking(host.as_ref(), move || {
        let store = ide_store::app_store(&scan_data_dir);
        let limit = (scan_config.max_sessions_per_run as usize).saturating_mul(4).max(32);
        let rows = list_recent_unarchived_tasks(&store, db_filter_key.as_deref(), since_ms, limit)?;
        Ok(rows)
    })
    .await?;

    // Merge live in-memory sessions from EVERY open trusted window so active turns not yet
    // flushed to DuckDB (across all windows and all agent providers) are always captured.
    let live_rows = host.agent_dispatcher().live_unarchived_sessions(since_ms);
    if !live_rows.is_empty() {
        let mut by_key: HashMap<(String, String), usize> = scanned_rows
            .iter()
            .enumerate()
            .map(|(i, r)| ((r.project_key.clone(), r.id.clone()), i))
            .collect();
        for row in live_rows {
            if let Some(ref only_pk) = filter_project_key
                && &row.project_key != only_pk
            {
                continue;
            }
            let key = (row.project_key.clone(), row.id.clone());
            if let Some(&idx) = by_key.get(&key) {
                let existing = &scanned_rows[idx];
                if row.updated_ms >= existing.updated_ms || row.entries.len() > existing.entries.len() {
                    scanned_rows[idx] = row;
                }
            } else {
                by_key.insert(key, scanned_rows.len());
                scanned_rows.push(row);
            }
        }
    }

    if cancel.is_cancelled() {
        return Err(IdeError::new(ErrorKind::Cancelled, "meditation cancelled"));
    }

    let ScannedBatch { mut sessions, projects, total_messages, new_messages, next_watermarks } = build_scanned_sessions(
        scanned_rows,
        &open_projects_map,
        |p| host.is_path_trusted(p),
        &scan_watermarks,
        config.max_sessions_per_run as usize,
        config.max_chars_per_session as usize,
    );
    let context_sources = to_context_sources(&sessions);
    let source_projects = distinct_source_projects(&context_sources);
    let source_agents = distinct_source_agents(&context_sources);
    let scan_finished = now_ms();
    {
        let mut d = live_detail.lock();
        d.sources = context_sources.clone();
        d.run.sessions_scanned = context_sources.len() as u32;
        d.run.messages_scanned = total_messages;
        d.run.new_messages_count = new_messages;
        d.run.source_projects = source_projects.clone();
        d.run.source_agents = source_agents.clone();
        if let Some(step) = d.steps.iter_mut().find(|s| s.id == "scan") {
            step.status = "completed".into();
            step.duration_ms = (scan_finished - scan_started).max(0.0) as u64;
            step.title = format!(
                "Scanned {} chats across {} project(s)",
                context_sources.len(),
                source_projects.len()
            );
            step.summary = format!("{total_messages} messages ({new_messages} new)");
            step.detail = Some(format_scan_step_detail(&context_sources));
        }
    }

    if sessions.is_empty()
        || (trigger == ReverieTrigger::Scheduled && new_messages < config.min_new_messages)
    {
        let finished = now_ms();
        let reason = if sessions.is_empty() {
            format!("No unarchived agent conversations found in the last {}h.", config.lookback_hours)
        } else {
            format!(
                "Skipped scheduled meditation: {new_messages} new messages below threshold ({}).",
                config.min_new_messages
            )
        };
        let rec = ReverieRunRecord {
            id: run_id.to_owned(),
            tier: ReverieTier::L1,
            trigger,
            status: ReverieRunStatus::Skipped,
            started_ms,
            finished_ms: Some(finished),
            duration_ms: (finished - started_ms).max(0.0) as u64,
            model_used: None,
            origin_window: origin_window.map(str::to_owned),
            origin_project_name: origin_project_name.map(str::to_owned),
            source_projects,
            source_agents,
            sessions_scanned: sessions.len() as u32,
            messages_scanned: total_messages,
            new_messages_count: new_messages,
            memories_compared: 0,
            wiki_pages_compared: 0,
            memory_upserted: 0,
            memory_deleted: 0,
            wiki_created: 0,
            wiki_updated: 0,
            input_tokens: None,
            output_tokens: None,
            reflection: Some(reason.clone()),
            hot_topics: Vec::new(),
            applied_memories: Vec::new(),
            applied_wiki: Vec::new(),
            error: None,
        };
        let mut detail = live_detail.lock().clone();
        detail.steps.push(ReverieExecutionStep {
            id: "skip".into(),
            phase: ReveriePhase::Scanning,
            kind: "skip".into(),
            title: "Skipped meditation".into(),
            status: "skipped".into(),
            started_ms: finished,
            duration_ms: 0,
            summary: reason,
            detail: None,
        });
        detail.run = rec.clone();
        return Ok((rec, detail, None));
    }

    // 1.5. Pre-summarize oversized sessions via the configured model (Map-Reduce) ONLY when
    // local structured compression still exceeds `max_chars_per_session`, so middle-of-session
    // insights are distilled rather than lost while avoiding extra calls on normal chats.
    let (presum_in_tokens, presum_out_tokens) = presummarize_oversized_sessions(
        host.as_ref(),
        origin_window,
        config,
        &mut sessions,
        live_detail,
        cancel,
        &on_phase,
    )
    .await?;

    if cancel.is_cancelled() {
        return Err(IdeError::new(ErrorKind::Cancelled, "meditation cancelled"));
    }

    // 2. Compare against existing Shared Memory and LLM Wiki.
    let compare_started = now_ms();
    {
        let mut d = live_detail.lock();
        d.steps.push(ReverieExecutionStep {
            id: "compare".into(),
            phase: ReveriePhase::Comparing,
            kind: "compare_memory".into(),
            title: "Compare against Shared Memory & LLM Wiki".into(),
            status: "running".into(),
            started_ms: compare_started,
            duration_ms: 0,
            summary: format!("Checking existing knowledge for {} project(s)…", projects.len()),
            detail: None,
        });
    }
    on_phase(
        ReveriePhase::Comparing,
        format!("Comparing {} conversations against Memory & LLM Wiki…", sessions.len()),
    );
    let cmp_host = host.clone();
    let cmp_config = config.clone();
    let mut ctx = run_blocking(host.as_ref(), move || {
        assemble_comparison_context(
            cmp_host.as_ref(),
            &cmp_config,
            projects,
            sessions,
            total_messages,
            new_messages,
            next_watermarks,
        )
    })
    .await?;

    let compare_finished = now_ms();
    {
        let mut d = live_detail.lock();
        d.compared_memories = ctx.compared_memories.clone();
        d.compared_wiki = ctx.compared_wiki.clone();
        d.run.memories_compared = ctx.memories_compared;
        d.run.wiki_pages_compared = ctx.wiki_pages_compared;
        let mem_lines: Vec<String> = ctx
            .compared_memories
            .iter()
            .map(|m| format!("- memory `{}` [{} · {} · {}]", m.key, m.project_name, m.origin, m.author))
            .collect();
        let wiki_lines: Vec<String> = ctx
            .compared_wiki
            .iter()
            .map(|w| format!("- wiki [[{}]] ({} · {})", w.title, w.kind, w.space))
            .collect();
        let mut combined = Vec::new();
        if !mem_lines.is_empty() {
            combined.push(format!("Shared Memory ({}):\n{}", mem_lines.len(), mem_lines.join("\n")));
        }
        if !wiki_lines.is_empty() {
            combined.push(format!("LLM Wiki ({}):\n{}", wiki_lines.len(), wiki_lines.join("\n")));
        }
        if let Some(step) = d.steps.iter_mut().find(|s| s.id == "compare") {
            step.status = "completed".into();
            step.duration_ms = (compare_finished - compare_started).max(0.0) as u64;
            step.title = format!(
                "Compared {} memories & {} LLM Wiki pages",
                ctx.memories_compared, ctx.wiki_pages_compared
            );
            step.summary = if combined.is_empty() {
                "No existing memory or wiki entries in scope".into()
            } else {
                format!("Loaded context for deduplication across {} project(s)", ctx.projects.len())
            };
            step.detail = (!combined.is_empty()).then(|| combined.join("\n\n"));
        }
    }

    if cancel.is_cancelled() {
        return Err(IdeError::new(ErrorKind::Cancelled, "meditation cancelled"));
    }

    // 2.5. Detect uncovered tech-stack integration topics (e.g., FastAPI + SQLAlchemy)
    // and trigger read-only reference lookups (or authorize proxy agent research).
    let allow_proxy_research = !ctx.stack_topics.is_empty() && config.update_memory;
    if allow_proxy_research {
        let research_started = now_ms();
        let topic_list: Vec<String> = ctx
            .stack_topics
            .iter()
            .map(|t| format!("- {} + {} ({}): {}", t.primary, t.companion, t.project_name, t.query))
            .collect();
        if config.model_mode == ReverieModelMode::AgentProxy {
            let mut d = live_detail.lock();
            d.steps.push(ReverieExecutionStep {
                id: "stack_research".into(),
                phase: ReveriePhase::Comparing,
                kind: "compare_memory".into(),
                title: format!(
                    "Queued {} tech-stack integration topic(s) for agent research",
                    ctx.stack_topics.len()
                ),
                status: "completed".into(),
                started_ms: research_started,
                duration_ms: 0,
                summary: "Proxy agent authorized for read-only docs/web lookup on detected stacks".into(),
                detail: Some(topic_list.join("\n")),
            });
        } else {
            {
                let mut d = live_detail.lock();
                d.steps.push(ReverieExecutionStep {
                    id: "stack_research".into(),
                    phase: ReveriePhase::Comparing,
                    kind: "compare_memory".into(),
                    title: format!("Research {} tech-stack integration topic(s)", ctx.stack_topics.len()),
                    status: "running".into(),
                    started_ms: research_started,
                    duration_ms: 0,
                    summary: "Looking up reusable framework/library integration references…".into(),
                    detail: Some(topic_list.join("\n")),
                });
            }
            on_phase(
                ReveriePhase::Comparing,
                format!("Researching {} detected tech-stack integration topic(s)…", ctx.stack_topics.len()),
            );
            let queries: Vec<String> = ctx.stack_topics.iter().take(3).map(|t| t.query.clone()).collect();
            let refs = fetch_web_verifications(&queries, &config.proxy, cancel).await;
            let research_finished = now_ms();
            let ref_count = refs.len();
            ctx.stack_references = refs;
            let mut d = live_detail.lock();
            if let Some(step) = d.steps.iter_mut().find(|s| s.id == "stack_research") {
                step.status = "completed".into();
                step.duration_ms = (research_finished - research_started).max(0.0) as u64;
                step.title = format!(
                    "Researched {} tech-stack topic(s) ({} reference snippet(s))",
                    ctx.stack_topics.len(),
                    ref_count
                );
                step.summary = if ref_count > 0 {
                    format!("Fetched {ref_count} reference snippet(s) for reusable stack Q&As")
                } else {
                    "Prepared tech-stack integration topics for model distillation".into()
                };
            }
        }
    }

    if cancel.is_cancelled() {
        return Err(IdeError::new(ErrorKind::Cancelled, "meditation cancelled"));
    }

    // 3. Meditate via configured Gateway, Independent Model, or Existing Agent Proxy.
    let model_hint = match config.model_mode {
        ReverieModelMode::Gateway => {
            if config.gateway_target.is_empty() {
                "Model Gateway (auto)".to_owned()
            } else {
                format!("Model Gateway ({})", config.gateway_target)
            }
        }
        ReverieModelMode::Custom => config.custom_model.clone(),
        ReverieModelMode::AgentProxy => {
            if config.proxy_agent_id.is_empty() {
                "Agent Proxy (auto)".to_owned()
            } else if config.proxy_agent_model.is_empty() {
                format!("Agent Proxy ({})", config.proxy_agent_id)
            } else {
                format!("Agent Proxy ({} / {})", config.proxy_agent_id, config.proxy_agent_model)
            }
        }
    };
    let (system_prompt, user_prompt) = build_meditation_prompts(config, &ctx);
    let full_prompt_preview = format!(
        "=== System Instructions ===\n{system_prompt}\n\n=== Context & Prompt ===\n{user_prompt}"
    );
    let meditate_started = now_ms();
    {
        let mut d = live_detail.lock();
        d.prompt_preview = Some(truncate_chars(&full_prompt_preview, MAX_PROMPT_PREVIEW_CHARS));
        d.steps.push(ReverieExecutionStep {
            id: "meditate".into(),
            phase: ReveriePhase::Meditating,
            kind: "llm_meditate".into(),
            title: format!("Meditate with {model_hint}"),
            status: "running".into(),
            started_ms: meditate_started,
            duration_ms: 0,
            summary: format!("Distilling {} chats into reusable Q&A Memory & LLM Wiki plan…", ctx.sessions.len()),
            detail: None,
        });
    }
    on_phase(ReveriePhase::Meditating, format!("Meditating with {model_hint}…"));

    let api_key = host.get_secret(SECRET_API_KEY);
    let reasoning = config.l1_reasoning_options();
    let response = call_meditation_model_with_options(
        host.as_ref(),
        origin_window,
        config,
        api_key,
        &system_prompt,
        &user_prompt,
        config.max_output_tokens,
        240,
        Some(&reasoning),
        allow_proxy_research,
        cancel,
    )
    .await?;

    if cancel.is_cancelled() {
        return Err(IdeError::new(ErrorKind::Cancelled, "meditation cancelled"));
    }

    let meditate_finished = now_ms();
    let total_input_tokens = add_opt_tokens(presum_in_tokens, response.input_tokens);
    let total_output_tokens = add_opt_tokens(presum_out_tokens, response.output_tokens);
    let raw_output_preview = truncate_chars(&response.text, MAX_RAW_OUTPUT_CHARS);
    {
        let mut d = live_detail.lock();
        d.raw_model_output = Some(raw_output_preview.clone());
        d.run.model_used = Some(response.model_used.clone());
        d.run.input_tokens = total_input_tokens;
        d.run.output_tokens = total_output_tokens;
    }

    let parsed_plan = parse_meditation_plan_checked(&response.text)?;
    let plan = parsed_plan.plan;
    let repair_note = if parsed_plan.repaired || !parsed_plan.warnings.is_empty() {
        tracing::warn!(
            repaired = parsed_plan.repaired,
            warnings = ?parsed_plan.warnings,
            "ThoughtReverie L1 meditation normalized non-standard JSON output"
        );
        if parsed_plan.repaired { " · repaired JSON" } else { " · normalized ops" }
    } else {
        ""
    };
    let plan_reflection = if plan.reflection.trim().is_empty() {
        None
    } else {
        Some(plan.reflection.clone())
    };
    let plan_hot_topics = plan.hot_topics.clone();
    {
        let mut d = live_detail.lock();
        d.run.reflection = plan_reflection.clone();
        d.run.hot_topics = plan_hot_topics.clone();
        if let Some(step) = d.steps.iter_mut().find(|s| s.id == "meditate") {
            step.status = "completed".into();
            step.duration_ms = (meditate_finished - meditate_started).max(0.0) as u64;
            step.title = format!("Meditated with {}", response.model_used);
            let tok = match (response.input_tokens, response.output_tokens) {
                (Some(i), Some(o)) => format!(" · {i} in / {o} out tokens"),
                _ => String::new(),
            };
            step.summary = format!(
                "Proposed {} memory op(s) & {} wiki op(s){tok}{repair_note}",
                plan.memory_ops.len(),
                plan.wiki_ops.len()
            );
            let mut detail_parts = Vec::new();
            if let Some(refl) = plan_reflection.as_ref() {
                detail_parts.push(refl.clone());
            }
            if !parsed_plan.warnings.is_empty() {
                detail_parts.push(format!("Validation notes:\n- {}", parsed_plan.warnings.join("\n- ")));
            }
            step.detail = if detail_parts.is_empty() {
                Some(raw_output_preview)
            } else {
                Some(detail_parts.join("\n\n"))
            };
        }
    }

    // 4. Consolidate distilled Q&A into Shared Memory & long-form knowledge into LLM Wiki.
    let dry_run = trigger == ReverieTrigger::DryRun;
    let consolidate_started = now_ms();
    {
        let mut d = live_detail.lock();
        d.steps.push(ReverieExecutionStep {
            id: "consolidate".into(),
            phase: ReveriePhase::Consolidating,
            kind: "apply_memory".into(),
            title: if dry_run {
                "Prepare dry-run preview of distilled knowledge".into()
            } else {
                "Consolidate Q&A Memory & LLM Wiki updates".into()
            },
            status: "running".into(),
            started_ms: consolidate_started,
            duration_ms: 0,
            summary: format!("Processing {} memory op(s) & {} wiki op(s)…", plan.memory_ops.len(), plan.wiki_ops.len()),
            detail: None,
        });
    }
    on_phase(
        ReveriePhase::Consolidating,
        if dry_run {
            "Preparing dry-run preview of distilled memories & wiki pages…".into()
        } else {
            "Consolidating Q&A memories & LLM Wiki knowledge…".into()
        },
    );

    let apply_host = host.clone();
    let apply_config = config.clone();
    let apply_run_id = run_id.to_owned();
    let apply_projects = ctx.projects.clone();
    let apply_sessions = ctx.sessions.clone();
    let apply_wiki_refs = ctx.compared_wiki.clone();
    let apply_stack_refs = ctx.stack_references.clone();
    let (applied_memories, applied_wiki, mem_upserted, mem_deleted, wiki_created, wiki_updated, touched_spaces) =
        run_blocking(host.as_ref(), move || {
            apply_meditation_plan_with_sources(
                apply_host.as_ref(),
                &apply_config,
                &apply_run_id,
                &apply_projects,
                &apply_sessions,
                &apply_wiki_refs,
                &apply_stack_refs,
                &plan,
                dry_run,
            )
        })
        .await?;

    if !dry_run {
        if mem_upserted > 0 || mem_deleted > 0 {
            host.notify_memory_changed();
        }
        for space in &touched_spaces {
            host.notify_wiki_space_changed(space);
        }
    }

    let finished = now_ms();
    let record = ReverieRunRecord {
        id: run_id.to_owned(),
        tier: ReverieTier::L1,
        trigger,
        status: ReverieRunStatus::Succeeded,
        started_ms,
        finished_ms: Some(finished),
        duration_ms: (finished - started_ms).max(0.0) as u64,
        model_used: Some(response.model_used),
        origin_window: origin_window.map(str::to_owned),
        origin_project_name: origin_project_name.map(str::to_owned),
        source_projects,
        source_agents,
        sessions_scanned: ctx.sessions.len() as u32,
        messages_scanned: ctx.total_messages,
        new_messages_count: ctx.new_messages,
        memories_compared: ctx.memories_compared,
        wiki_pages_compared: ctx.wiki_pages_compared,
        memory_upserted: mem_upserted,
        memory_deleted: mem_deleted,
        wiki_created,
        wiki_updated,
        input_tokens: total_input_tokens,
        output_tokens: total_output_tokens,
        reflection: plan_reflection,
        hot_topics: plan_hot_topics,
        applied_memories: applied_memories.clone(),
        applied_wiki: applied_wiki.clone(),
        error: None,
    };

    let mut detail = live_detail.lock().clone();
    detail.origin_window = origin_window.map(str::to_owned);
    detail.origin_project_name = origin_project_name.map(str::to_owned);
    detail.origin_project_root = origin_project_root.map(str::to_owned);
    if let Some(step) = detail.steps.iter_mut().find(|s| s.id == "consolidate") {
        step.status = "completed".into();
        step.duration_ms = (finished - consolidate_started).max(0.0) as u64;
        step.title = if dry_run {
            format!(
                "Previewed {} Q&A memory & {} Wiki update(s)",
                applied_memories.len(),
                applied_wiki.len()
            )
        } else {
            format!(
                "Saved {} Q&A memory & {} Wiki update(s)",
                mem_upserted + mem_deleted,
                wiki_created + wiki_updated
            )
        };
        step.summary = format!(
            "Memory: +{mem_upserted} / -{mem_deleted} · Wiki: +{wiki_created} created, {wiki_updated} updated"
        );
        let mut lines = Vec::new();
        for m in &applied_memories {
            lines.push(format!("- [memory:{}] `{}` ({}) — {}", m.action, m.key, m.project_name, m.question));
        }
        for w in &applied_wiki {
            lines.push(format!("- [wiki:{}] [[{}]] ({}) — {}", w.action, w.title, w.space, w.summary));
        }
        step.detail = (!lines.is_empty()).then(|| lines.join("\n"));
    }
    detail.run = record.clone();

    Ok((record, detail, if dry_run { None } else { Some(ctx.next_watermarks) }))
}

async fn call_meditation_model(
    host: &dyn ReverieHost,
    calling_window: Option<&str>,
    config: &ReverieConfig,
    custom_api_key: Option<String>,
    system_prompt: &str,
    user_prompt: &str,
    max_tokens: u32,
    agent_timeout_secs: u64,
    cancel: &CancellationToken,
) -> IdeResult<ide_gateway::GatewayChatResponse> {
    let reasoning = config.l1_reasoning_options();
    call_meditation_model_with_options(
        host,
        calling_window,
        config,
        custom_api_key,
        system_prompt,
        user_prompt,
        max_tokens,
        agent_timeout_secs,
        Some(&reasoning),
        false,
        cancel,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn call_meditation_model_with_options(
    host: &dyn ReverieHost,
    calling_window: Option<&str>,
    config: &ReverieConfig,
    custom_api_key: Option<String>,
    system_prompt: &str,
    user_prompt: &str,
    max_tokens: u32,
    agent_timeout_secs: u64,
    reasoning: Option<&ChatReasoningOptions>,
    allow_proxy_research: bool,
    cancel: &CancellationToken,
) -> IdeResult<ide_gateway::GatewayChatResponse> {
    match config.model_mode {
        ReverieModelMode::Gateway => {
            host.gateway()
                .complete_chat_with_reasoning_and_proxy(
                    &config.gateway_target,
                    system_prompt,
                    user_prompt,
                    config.temperature,
                    max_tokens,
                    reasoning,
                    Some(&config.proxy),
                    AGENT_ID,
                    cancel,
                )
                .await
        }
        ReverieModelMode::Custom => {
            let endpoint = DirectChatEndpoint {
                protocol: config.custom_protocol,
                base_url: config.custom_base_url.clone(),
                model: config.custom_model.clone(),
                api_key: custom_api_key,
                timeout_seconds: 180,
                proxy: config.proxy.clone(),
            };
            host.gateway()
                .complete_chat_direct_with_reasoning(
                    &endpoint,
                    system_prompt,
                    user_prompt,
                    config.temperature,
                    max_tokens,
                    reasoning,
                    cancel,
                )
                .await
        }
        ReverieModelMode::AgentProxy => {
            call_meditation_via_agent_proxy(
                host,
                calling_window,
                config,
                system_prompt,
                user_prompt,
                agent_timeout_secs,
                reasoning,
                allow_proxy_research,
                cancel,
            )
            .await
        }
    }
}

fn build_agent_proxy_prompt(system_prompt: &str, user_prompt: &str, allow_proxy_research: bool) -> String {
    let tool_rule = if allow_proxy_research {
        "- Do NOT edit workspace files or run mutating shell commands. You MAY use read-only web/documentation/wiki search tools to look up accurate, reusable usage & integration patterns for the detected project tech-stack combinations (e.g., FastAPI + SQLAlchemy session management) or verify uncertain claims."
    } else {
        "- Do NOT invoke tools, read/edit workspace files, or run shell commands.\n\
         - Analyze only the context provided below and answer directly in your final message."
    };
    format!(
        "{system_prompt}\n\n\
         IMPORTANT EXECUTION RULES (ThoughtReverie Agent Proxy):\n\
         {tool_rule}\n\n\
         ---\n\n\
         {user_prompt}"
    )
}

fn resolve_proxy_provider<'a>(
    providers: &'a [AgentProvider],
    requested_id: &str,
) -> IdeResult<&'a AgentProvider> {
    let trimmed = requested_id.trim();
    if trimmed.eq_ignore_ascii_case(AGENT_ID) {
        return Err(IdeError::invalid(
            "ThoughtReverie cannot proxy to itself; select another installed agent",
        ));
    }
    if !trimmed.is_empty() {
        let found = providers
            .iter()
            .find(|p| p.id.eq_ignore_ascii_case(trimmed))
            .ok_or_else(|| {
                IdeError::not_found(format!(
                    "Proxy agent `{trimmed}` is not configured in the active window"
                ))
            })?;
        if !found.installed {
            return Err(IdeError::unavailable(format!(
                "Proxy agent `{}` ({}) is not installed; install it in Agent Setup or pick another agent",
                found.name, found.id
            )));
        }
        return Ok(found);
    }

    providers
        .iter()
        .find(|p| p.installed && !p.id.eq_ignore_ascii_case(AGENT_ID))
        .ok_or_else(|| {
            IdeError::unavailable(
                "No installed coding agents are available for ThoughtReverie Agent Proxy; install an agent in Agent Setup or switch to Model Gateway",
            )
        })
}

fn extract_proxy_reply(entries: &[AgentEntry]) -> Option<String> {
    // Collect all consecutive assistant replies from the latest turn (after the last user message).
    let last_user_idx = entries
        .iter()
        .rposition(|e| matches!(e, AgentEntry::User { .. }));
    let slice = match last_user_idx {
        Some(idx) => &entries[idx + 1..],
        None => entries,
    };
    let parts: Vec<&str> = slice
        .iter()
        .filter_map(|e| match e {
            AgentEntry::Agent { text } if !text.trim().is_empty() => Some(text.trim()),
            _ => None,
        })
        .collect();
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n\n"))
    }
}

fn pick_auto_approve_option(options: &[ide_agent::AgentPermissionOption]) -> Option<String> {
    options
        .iter()
        .find(|o| o.kind == "allow_always")
        .or_else(|| options.iter().find(|o| o.kind == "allow_once"))
        .or_else(|| options.iter().find(|o| o.kind.starts_with("allow")))
        .map(|o| o.id.clone())
}

#[allow(clippy::too_many_arguments)]
async fn call_meditation_via_agent_proxy(
    host: &dyn ReverieHost,
    calling_window: Option<&str>,
    config: &ReverieConfig,
    system_prompt: &str,
    user_prompt: &str,
    timeout_secs: u64,
    reasoning: Option<&ChatReasoningOptions>,
    allow_proxy_research: bool,
    cancel: &CancellationToken,
) -> IdeResult<ide_gateway::GatewayChatResponse> {
    let started = std::time::Instant::now();
    let windows = host.agent_dispatcher().list_windows(calling_window);
    let target_window = calling_window
        .and_then(|w| windows.iter().find(|item| item.window == w && item.trusted))
        .or_else(|| windows.iter().find(|item| item.trusted && !item.light))
        .or_else(|| windows.iter().find(|item| item.trusted))
        .map(|w| w.window.clone())
        .ok_or_else(|| {
            IdeError::unavailable(
                "Proxy to Existing Agent requires at least one open trusted project window",
            )
        })?;

    let resolved = host
        .agent_dispatcher()
        .resolve_window(Some(&target_window), calling_window)?;
    resolved.require_trust()?;

    let providers = resolved.manager.providers();
    let provider = resolve_proxy_provider(&providers, &config.proxy_agent_id)?;
    let provider_id = provider.id.clone();
    let provider_name = provider.name.clone();

    let mut agent_config = ide_agent::bypass_approval_choices(&provider.config);
    let requested_model = config.proxy_agent_model.trim();
    if !requested_model.is_empty() {
        let model_opt_id = provider
            .config
            .iter()
            .find(|o| o.category.as_deref() == Some("model"))
            .map(|o| o.id.clone())
            .unwrap_or_else(|| "model".to_owned());
        agent_config.push(AgentConfigChoice {
            id: model_opt_id,
            value: requested_model.to_owned(),
        });
    }
    if let Some(effort) = reasoning.and_then(|r| r.effort.as_deref())
        && let Some(effort_opt) = provider.config.iter().find(|o| {
            let id_l = o.id.to_ascii_lowercase();
            let cat_l = o.category.as_deref().unwrap_or("").to_ascii_lowercase();
            cat_l == "thought_level" || id_l.contains("effort") || id_l.contains("reasoning") || id_l.contains("thinking")
        })
        && let Some(choice) = effort_opt
            .values
            .iter()
            .find(|v| v.value.eq_ignore_ascii_case(effort) || v.name.eq_ignore_ascii_case(effort))
    {
        agent_config.push(AgentConfigChoice { id: effort_opt.id.clone(), value: choice.value.clone() });
    }

    let combined_prompt = build_agent_proxy_prompt(system_prompt, user_prompt, allow_proxy_research);
    let req = NewAgentTask {
        provider: provider_id.clone(),
        prompt: AgentPrompt { text: combined_prompt, ..Default::default() },
        instructions: None,
        config: agent_config,
        isolation: Isolation::Local,
        ephemeral: true,
        ..Default::default()
    };

    let (resolved, task) = host
        .agent_dispatcher()
        .spawn_hidden(Some(&target_window), calling_window, req)
        .await?;
    let task_id = task.id.clone();

    let deadline = std::time::Instant::now() + Duration::from_secs(timeout_secs.clamp(15, 300));
    let mut final_task;

    loop {
        tokio::select! {
            _ = cancel.cancelled() => {
                let _ = resolved.manager.cancel(&task_id, None);
                let _ = resolved.manager.delete(&task_id, false, false).await;
                return Err(IdeError::new(ErrorKind::Cancelled, "meditation cancelled"));
            }
            _ = tokio::time::sleep(Duration::from_millis(300)) => {}
        }

        final_task = resolved.manager.task_snapshot(&task_id);

        let status = final_task.as_ref().map(|t| t.status);
        match status {
            Some(AgentStatus::Starting | AgentStatus::Running) => {
                if std::time::Instant::now() >= deadline {
                    let _ = resolved.manager.cancel(&task_id, None);
                    let _ = resolved.manager.delete(&task_id, false, false).await;
                    return Err(IdeError::internal(format!(
                        "Proxy agent `{provider_name}` ({provider_id}) timed out after {timeout_secs}s"
                    )));
                }
            }
            Some(AgentStatus::NeedsInput) => {
                // ThoughtReverie runs unattended in the background: auto-approve any pending
                // tool/permission requests instead of pausing for manual human approval.
                let entries = resolved.manager.entries(&task_id, None).unwrap_or_default();
                let mut auto_approved = 0usize;
                for entry in &entries {
                    if let AgentEntry::Permission { id, options, questions, form: None, chosen: None, .. } = entry
                        && questions.is_empty()
                        && let Some(option_id) = pick_auto_approve_option(options)
                    {
                        if resolved.manager.respond(&task_id, *id, Some(option_id)).is_ok() {
                            auto_approved += 1;
                        }
                    }
                }
                if auto_approved > 0 {
                    continue;
                }
                let _ = resolved.manager.cancel(&task_id, None);
                let _ = resolved.manager.delete(&task_id, false, false).await;
                return Err(IdeError::unavailable(format!(
                    "Proxy agent `{provider_name}` ({provider_id}) paused waiting for interactive approval/input"
                )));
            }
            Some(AgentStatus::Failed | AgentStatus::Limited) => {
                let err_msg = final_task
                    .as_ref()
                    .and_then(|t| t.error.clone())
                    .unwrap_or_else(|| format!("Proxy agent `{provider_name}` ({provider_id}) failed"));
                let _ = resolved.manager.delete(&task_id, false, false).await;
                return Err(IdeError::internal(err_msg));
            }
            Some(AgentStatus::Ready | AgentStatus::Archived) | None => break,
        }
    }

    let entries = resolved.manager.entries(&task_id, None).unwrap_or_default();
    let reply = extract_proxy_reply(&entries);
    let _ = resolved.manager.delete(&task_id, false, false).await;

    let text = reply.ok_or_else(|| {
        IdeError::internal(format!(
            "Proxy agent `{provider_name}` ({provider_id}) finished without returning a response"
        ))
    })?;

    let reported_model = final_task
        .as_ref()
        .and_then(|t| t.model.clone())
        .filter(|m| !m.trim().is_empty())
        .or_else(|| (!requested_model.is_empty()).then(|| requested_model.to_owned()));
    let model_used = match reported_model {
        Some(m) => format!("agent:{provider_id}/{m}"),
        None => format!("agent:{provider_id}"),
    };

    Ok(ide_gateway::GatewayChatResponse {
        text,
        model_used,
        provider_id: Some(provider_id),
        route_id: None,
        input_tokens: None,
        output_tokens: None,
        latency_ms: started.elapsed().as_millis() as u64,
    })
}

struct ScannedBatch {
    sessions: Vec<ScannedSession>,
    projects: BTreeMap<String, ScannedProject>,
    total_messages: u32,
    new_messages: u32,
    next_watermarks: HashMap<String, f64>,
}

fn build_scanned_sessions(
    rows: Vec<CrossProjectTaskRow>,
    open_projects: &HashMap<String, OpenProjectInfo>,
    is_trusted: impl Fn(&Path) -> bool,
    watermarks: &HashMap<String, f64>,
    max_sessions: usize,
    max_chars_per_session: usize,
) -> ScannedBatch {
    let mut candidates = Vec::new();
    let mut projects = BTreeMap::new();

    // Always seed every open trusted window so cross-window Shared Memory, LLM Wiki, and tech
    // stacks from every window participate in the meditation cycle.
    for (pk, info) in open_projects {
        if !info.trusted {
            continue;
        }
        projects.entry(pk.clone()).or_insert_with(|| ScannedProject {
            project_key: pk.clone(),
            project_name: info.name.clone(),
            project_root: Some(info.root.clone()),
            window_labels: info.window_labels.clone(),
            tech_stack: detect_project_tech_stack(&info.root),
        });
    }

    for row in rows {
        let task = &row.metadata["task"];
        let provider = task.get("provider").and_then(Value::as_str).unwrap_or("agent").to_owned();
        if provider == AGENT_ID {
            continue;
        }
        let title = task.get("title").and_then(Value::as_str).unwrap_or("Untitled session").to_owned();
        if title.starts_with("ThoughtReverie")
            || row.metadata.get("ephemeral").and_then(Value::as_bool).unwrap_or(false)
            || row.metadata.get("hidden").and_then(Value::as_bool).unwrap_or(false)
        {
            continue;
        }

        let (project_name, project_root, trusted, window_labels) =
            if let Some(info) = open_projects.get(&row.project_key) {
                (info.name.clone(), Some(info.root.clone()), info.trusted, info.window_labels.clone())
            } else {
                let root_str = task
                    .get("projectRoot")
                    .and_then(Value::as_str)
                    .or_else(|| task.get("cwd").and_then(Value::as_str))
                    .unwrap_or("");
                let root_path = (!root_str.is_empty()).then(|| PathBuf::from(root_str));
                let trusted = root_path.as_deref().map(&is_trusted).unwrap_or(false);
                let name = root_path
                    .as_deref()
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy().into_owned())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| row.project_key.clone());
                (name, root_path, trusted, Vec::new())
            };
        if !trusted {
            continue;
        }

        let wm_key = format!("{}::{}", row.project_key, row.id);
        let prev_wm = watermarks.get(&wm_key).copied().unwrap_or(0.0);
        let extracted = extract_session_digest_full(&row, prev_wm, max_chars_per_session);
        if extracted.msg_count == 0 || extracted.digest.trim().is_empty() {
            continue;
        }

        let root_str_opt = project_root.as_ref().map(|p| p.to_string_lossy().into_owned());
        projects.entry(row.project_key.clone()).or_insert_with(|| {
            let tech_stack = project_root
                .as_deref()
                .map(detect_project_tech_stack)
                .unwrap_or_default();
            ScannedProject {
                project_key: row.project_key.clone(),
                project_name: project_name.clone(),
                project_root,
                window_labels: window_labels.clone(),
                tech_stack,
            }
        });

        candidates.push(ScannedSession {
            watermark_key: wm_key,
            project_key: row.project_key,
            project_name,
            project_root: root_str_opt,
            window_labels,
            task_id: row.id,
            title,
            provider,
            updated_ms: row.updated_ms,
            is_new_activity: row.updated_ms > prev_wm + 1.0 || extracted.new_msg_count > 0,
            message_count: extracted.msg_count,
            new_message_count: if extracted.new_msg_count > 0 {
                extracted.new_msg_count
            } else if row.updated_ms > prev_wm + 1.0 {
                extracted.msg_count
            } else {
                0
            },
            digest: extracted.digest,
            oversized_transcript: extracted.oversized_transcript,
        });
    }

    // Strategic cross-window & cross-agent ranking: prioritize sessions with new activity first,
    // then recency, while guaranteeing fair round-robin representation across EVERY open window
    // and every active agent provider before filling remaining slots.
    candidates.sort_by(|a, b| {
        b.is_new_activity
            .cmp(&a.is_new_activity)
            .then_with(|| (!b.window_labels.is_empty()).cmp(&(!a.window_labels.is_empty())))
            .then_with(|| b.new_message_count.cmp(&a.new_message_count))
            .then_with(|| b.updated_ms.total_cmp(&a.updated_ms))
    });
    if candidates.len() > max_sessions {
        let mut chosen_indices: Vec<usize> = Vec::with_capacity(max_sessions);
        let mut chosen_set: HashSet<usize> = HashSet::with_capacity(max_sessions);
        // Pass 1: at least one newest session per distinct (project_key, provider) pair.
        let mut seen_buckets: HashSet<(String, String)> = HashSet::new();
        for (idx, c) in candidates.iter().enumerate() {
            if chosen_indices.len() >= max_sessions {
                break;
            }
            if seen_buckets.insert((c.project_key.clone(), c.provider.clone())) {
                chosen_indices.push(idx);
                chosen_set.insert(idx);
            }
        }
        // Pass 2: fill remaining capacity in ranked order.
        for idx in 0..candidates.len() {
            if chosen_indices.len() >= max_sessions {
                break;
            }
            if chosen_set.insert(idx) {
                chosen_indices.push(idx);
            }
        }
        chosen_indices.sort_unstable();
        candidates = chosen_indices.into_iter().map(|i| candidates[i].clone()).collect();
    }

    let mut total_messages = 0u32;
    let mut new_messages = 0u32;
    let mut next_watermarks = HashMap::new();
    let kept_projects: HashSet<String> = candidates.iter().map(|s| s.project_key.clone()).collect();
    projects.retain(|k, _| {
        kept_projects.contains(k) || open_projects.get(k).is_some_and(|info| info.trusted)
    });
    for s in &candidates {
        total_messages += s.message_count;
        new_messages += s.new_message_count;
        next_watermarks.insert(s.watermark_key.clone(), s.updated_ms);
    }

    ScannedBatch { sessions: candidates, projects, total_messages, new_messages, next_watermarks }
}

fn add_opt_tokens(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.saturating_add(y)),
        (Some(x), None) => Some(x),
        (None, Some(y)) => Some(y),
        (None, None) => None,
    }
}

struct ExtractedSessionDigest {
    digest: String,
    oversized_transcript: Option<String>,
    msg_count: u32,
    new_msg_count: u32,
}

#[cfg(test)]
fn extract_session_digest(row: &CrossProjectTaskRow, prev_wm: f64, max_chars: usize) -> (String, u32, u32) {
    let out = extract_session_digest_full(row, prev_wm, max_chars);
    (out.digest, out.msg_count, out.new_msg_count)
}

fn first_meaningful_line(text: &str, max_chars: usize) -> String {
    let best = text
        .lines()
        .map(str::trim)
        .find(|l| {
            !l.is_empty()
                && !l.starts_with("```")
                && !l.starts_with("~~~")
                && !l.starts_with("…")
        })
        .unwrap_or("");
    clip_line_chars(best, max_chars)
}

fn extract_session_digest_full(row: &CrossProjectTaskRow, prev_wm: f64, max_chars: usize) -> ExtractedSessionDigest {
    let mut raw_turns: Vec<(&'static str, &str, bool)> = Vec::new();
    for entry in &row.entries {
        let label = match entry.kind.as_str() {
            "user" => "User",
            "agent" => "Agent",
            _ => continue,
        };
        let raw_text = entry
            .text
            .as_deref()
            .or_else(|| entry.payload.get("text").and_then(Value::as_str))
            .unwrap_or("")
            .trim();
        if raw_text.is_empty() {
            continue;
        }
        let is_new = entry.at.is_some_and(|t| t > prev_wm + 1.0);
        raw_turns.push((label, raw_text, is_new));
    }

    if raw_turns.is_empty() {
        return ExtractedSessionDigest {
            digest: String::new(),
            oversized_transcript: None,
            msg_count: 0,
            new_msg_count: 0,
        };
    }

    let has_watermark = prev_wm > 0.0;
    // Stage 1: Clean structural noise (large JSON payloads, long code/diff/log blocks, base64,
    // ANSI escapes) without discarding prose from the middle of messages.
    let mut structured_turns: Vec<(&'static str, String, String, bool)> = Vec::with_capacity(raw_turns.len());
    for (idx, (label, raw_text, is_new)) in raw_turns.into_iter().enumerate() {
        let structured = clean_message_structure(raw_text);
        if structured.is_empty() {
            continue;
        }
        let turn_cap = if is_new || (!has_watermark && idx > 0) {
            MAX_NEW_TURN_CHARS
        } else {
            MAX_CONTEXT_TURN_CHARS
        };
        let distilled = distill_long_text(&structured, turn_cap);
        if distilled.is_empty() {
            continue;
        }
        structured_turns.push((label, structured, distilled, is_new));
    }

    let msg_count = structured_turns.len() as u32;
    let new_msg_count = structured_turns.iter().filter(|(_, _, _, is_new)| *is_new).count() as u32;
    if structured_turns.is_empty() {
        return ExtractedSessionDigest {
            digest: String::new(),
            oversized_transcript: None,
            msg_count: 0,
            new_msg_count: 0,
        };
    }

    // Determine active window: when a watermark already exists and new turns arrived, avoid
    // re-sending stale pre-watermark history verbatim; keep the opening goal + small lead-in +
    // all new turns.
    let tail_min_idx = if has_watermark && new_msg_count > 0 {
        structured_turns
            .iter()
            .enumerate()
            .skip(1)
            .find(|(_, (_, _, _, is_new))| *is_new)
            .map(|(first_new, _)| first_new.saturating_sub(MAX_PRE_WATERMARK_CONTEXT_TURNS).max(1))
            .unwrap_or(1)
    } else {
        1
    };

    // Assemble the full structured transcript of the relevant window to detect whether Stage-1 LLM
    // pre-summarization should be invoked (i.e. relevant content still exceeds `max_chars`).
    let mut relevant_full_parts: Vec<String> = Vec::new();
    if let Some((role, full, _, _)) = structured_turns.first() {
        relevant_full_parts.push(format!("[{role}]: {full}"));
    }
    for (role, full, _, _) in structured_turns.iter().skip(tail_min_idx) {
        relevant_full_parts.push(format!("[{role}]: {full}"));
    }
    let relevant_full_joined = relevant_full_parts.join("\n");
    let relevant_full_chars = relevant_full_joined.chars().count();

    // Build local extractive digest within `max_chars`, retaining compact 1-line notes for any
    // middle turns that did not fit in full so key middle decisions are never silently dropped.
    let mut selected = Vec::new();
    let mut used = 0usize;
    if let Some((role, _, distilled, _)) = structured_turns.first() {
        let line = format!("[{role}]: {distilled}");
        used += line.len();
        selected.push((0usize, line));
    }

    let mut tail = Vec::new();
    for (idx, (role, _, distilled, _)) in structured_turns.iter().enumerate().skip(tail_min_idx).rev() {
        let line = format!("[{role}]: {distilled}");
        if used + line.len() + 2 > max_chars && !tail.is_empty() {
            break;
        }
        used += line.len() + 2;
        tail.push((idx, line));
    }
    tail.reverse();

    let first_tail_idx = tail.first().map(|(i, _)| *i).unwrap_or(structured_turns.len());
    let omitted_range_start = tail_min_idx;
    let omitted_range_end = first_tail_idx;
    let omitted_middle_count = omitted_range_end.saturating_sub(omitted_range_start);

    if omitted_middle_count > 0 {
        let mut middle_notes = Vec::new();
        let step = (omitted_middle_count / MAX_MIDDLE_TURN_NOTES).max(1);
        for (idx, (role, _, distilled, _)) in structured_turns
            .iter()
            .enumerate()
            .take(omitted_range_end)
            .skip(omitted_range_start)
            .step_by(step)
            .take(MAX_MIDDLE_TURN_NOTES)
        {
            let snippet = first_meaningful_line(distilled, 120);
            if !snippet.is_empty() {
                middle_notes.push(format!("  - #{idx} [{role}]: {snippet}"));
            }
        }
        if !middle_notes.is_empty() {
            let block = format!(
                "… ({omitted_middle_count} middle messages condensed):\n{}",
                middle_notes.join("\n")
            );
            selected.push((0, block));
        } else {
            selected.push((0, format!("… ({omitted_middle_count} earlier messages omitted) …")));
        }
    } else if first_tail_idx > 1 {
        let pre_wm_skipped = first_tail_idx.saturating_sub(1);
        selected.push((0, format!("… ({pre_wm_skipped} earlier messages omitted) …")));
    }

    selected.extend(tail);
    let digest = selected.into_iter().map(|(_, line)| line).collect::<Vec<_>>().join("\n");

    // Populate `oversized_transcript` ONLY when the structured relevant transcript genuinely
    // exceeds `max_chars`, so normal sessions incur zero extra LLM calls.
    let oversized_transcript = if relevant_full_chars > max_chars {
        Some(distill_long_text(&relevant_full_joined, MAX_PRESUMMARY_SESSION_CHARS))
    } else {
        None
    };

    ExtractedSessionDigest { digest, oversized_transcript, msg_count, new_msg_count }
}

fn strip_ansi_escapes(s: &str) -> std::borrow::Cow<'_, str> {
    if !s.contains('\x1b') {
        return std::borrow::Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(ch);
    }
    std::borrow::Cow::Owned(out)
}

fn format_byte_size(bytes: usize) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

const HIGH_SIGNAL_JSON_KEYS: &[&str] = &[
    "error", "err", "message", "msg", "reason", "status", "code", "title", "name", "id", "type", "kind", "path",
    "file", "url", "model", "action", "command", "summary", "result",
];

fn format_short_json_scalar(val: &Value, max_chars: usize) -> Option<String> {
    match val {
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() || trimmed.contains("data:image/") || looks_like_dense_blob(trimmed) {
                return None;
            }
            let one_line = trimmed.lines().next().unwrap_or(trimmed).trim();
            Some(format!("\"{}\"", clip_line_chars(one_line, max_chars)))
        }
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn collect_key_json_highlights(map: &serde_json::Map<String, Value>) -> Vec<String> {
    let mut highlights = Vec::new();
    for &key in HIGH_SIGNAL_JSON_KEYS {
        if highlights.len() >= 5 {
            break;
        }
        let Some(val) = map.get(key) else {
            continue;
        };
        if let Some(formatted) = format_short_json_scalar(val, 72) {
            highlights.push(format!("{key}={formatted}"));
        } else if let Value::Object(nested) = val {
            for sub in ["message", "msg", "code", "type", "status", "name", "id"] {
                if let Some(sub_val) = nested.get(sub).and_then(|v| format_short_json_scalar(v, 72)) {
                    highlights.push(format!("{key}.{sub}={sub_val}"));
                    break;
                }
            }
        }
    }
    highlights
}

fn summarize_json_value(value: &Value, raw_bytes: usize) -> String {
    let size = format_byte_size(raw_bytes);
    match value {
        Value::Object(map) => {
            let highlights = collect_key_json_highlights(map);
            let keys: Vec<&str> = map.keys().take(6).map(String::as_str).collect();
            let suffix = if map.len() > keys.len() { ", …" } else { "" };
            if highlights.is_empty() {
                format!("[json object: keys=[{}{}] ({} keys, {size} summarized)]", keys.join(", "), suffix, map.len())
            } else {
                format!(
                    "[json object ({size}, {} keys): {}; keys=[{}{}]]",
                    map.len(),
                    highlights.join(", "),
                    keys.join(", "),
                    suffix
                )
            }
        }
        Value::Array(items) => {
            let sample = items.first().and_then(Value::as_object).map(|m| {
                let highlights = collect_key_json_highlights(m);
                let keys: Vec<&str> = m.keys().take(5).map(String::as_str).collect();
                let suffix = if m.len() > keys.len() { ", …" } else { "" };
                if highlights.is_empty() {
                    format!("; item keys=[{}{}]", keys.join(", "), suffix)
                } else {
                    format!("; sample: {} (keys=[{}{}])", highlights.join(", "), keys.join(", "), suffix)
                }
            });
            format!(
                "[json array: {} items{} ({size} summarized)]",
                items.len(),
                sample.as_deref().unwrap_or("")
            )
        }
        _ => format!("[json value ({size} summarized)]"),
    }
}

fn looks_like_dense_blob(s: &str) -> bool {
    if s.len() < 180 {
        return false;
    }
    let longest_token = s.split_whitespace().map(str::len).max().unwrap_or(0);
    longest_token >= 180 && !s.contains("://")
}

fn clip_line_chars(line: &str, max_chars: usize) -> String {
    let count = line.chars().count();
    if count <= max_chars {
        return line.to_owned();
    }
    let keep = max_chars.saturating_sub(1);
    let head: String = line.chars().take(keep).collect();
    format!("{head}…")
}

fn is_high_signal_code_or_log_line(trimmed: &str) -> bool {
    let lower = trimmed.to_ascii_lowercase();
    lower.contains("error")
        || lower.contains("failed")
        || lower.contains("panic")
        || lower.contains("exception")
        || lower.contains("caused by")
        || lower.contains("warn")
        || trimmed.starts_with("fn ")
        || trimmed.starts_with("pub fn ")
        || trimmed.starts_with("pub async fn ")
        || trimmed.starts_with("async fn ")
        || trimmed.starts_with("pub struct ")
        || trimmed.starts_with("struct ")
        || trimmed.starts_with("enum ")
        || trimmed.starts_with("pub enum ")
        || trimmed.starts_with("impl ")
        || trimmed.starts_with("class ")
        || trimmed.starts_with("interface ")
        || trimmed.starts_with("export ")
        || trimmed.starts_with("function ")
        || trimmed.starts_with("def ")
        || trimmed.starts_with("CREATE TABLE")
        || trimmed.starts_with("SELECT ")
}

fn compress_fenced_block(fence: &str, lang: &str, lines: &[&str]) -> String {
    let body = lines.join("\n");
    let trimmed_body = body.trim();
    let is_json_lang = lang.eq_ignore_ascii_case("json") || lang.eq_ignore_ascii_case("jsonc");
    let looks_json = is_json_lang || trimmed_body.starts_with('{') || trimmed_body.starts_with('[');

    // Summarize large JSON blocks by preserving key fields + schema instead of raw payloads.
    if looks_json && trimmed_body.len() > 260 {
        if let Ok(val) = serde_json::from_str::<Value>(trimmed_body) {
            return summarize_json_value(&val, trimmed_body.len());
        }
        // Partial/malformed JSON: extract lines mentioning high-signal keys across the block.
        let mut picked: Vec<String> = Vec::new();
        for line in lines {
            let t = line.trim();
            if t.is_empty() {
                continue;
            }
            let lower = t.to_ascii_lowercase();
            if HIGH_SIGNAL_JSON_KEYS.iter().any(|k| lower.contains(&format!("\"{k}\""))) {
                picked.push(clip_line_chars(t, 140));
                if picked.len() >= 6 {
                    break;
                }
            }
        }
        if picked.is_empty() {
            picked = lines
                .iter()
                .map(|l| l.trim())
                .filter(|l| !l.is_empty())
                .take(3)
                .map(|l| clip_line_chars(l, 140))
                .collect();
        }
        let omitted = lines.len().saturating_sub(picked.len());
        return format!(
            "{fence}{lang}\n{}\n… [json block summarized: {omitted} lines / {} omitted]\n{fence}",
            picked.join("\n"),
            format_byte_size(trimmed_body.len())
        );
    }

    // Keep short code/command snippets intact.
    if lines.len() <= 8 && body.len() <= 400 {
        return format!("{fence}{lang}\n{body}\n{fence}");
    }

    // Diff / patch blocks: preserve file headers & hunk headers + representative changes.
    let is_diff = lang.eq_ignore_ascii_case("diff")
        || lang.eq_ignore_ascii_case("patch")
        || lines.iter().any(|l| l.starts_with("diff --git "));
    if is_diff {
        let mut kept: Vec<String> = Vec::new();
        let mut change_lines = 0usize;
        for line in lines {
            let t = line.trim_end();
            if t.starts_with("diff --git ")
                || t.starts_with("--- ")
                || t.starts_with("+++ ")
                || t.starts_with("@@ ")
            {
                kept.push(clip_line_chars(t, 140));
            } else if (t.starts_with('+') || t.starts_with('-')) && change_lines < 6 {
                kept.push(clip_line_chars(t, 140));
                change_lines += 1;
            }
            if kept.len() >= 12 {
                break;
            }
        }
        let omitted = lines.len().saturating_sub(kept.len());
        return format!(
            "{fence}{lang}\n{}\n… [diff summarized: {omitted} lines omitted]\n{fence}",
            kept.join("\n")
        );
    }

    // General code/log blocks: keep opening context + high-signal error/signature lines across
    // the entire block + closing summary lines.
    let mut selected_indices: Vec<usize> = Vec::new();
    for (idx, line) in lines.iter().enumerate() {
        if !line.trim().is_empty() {
            selected_indices.push(idx);
            if selected_indices.len() >= 2 {
                break;
            }
        }
    }
    for (idx, line) in lines.iter().enumerate() {
        let t = line.trim();
        if t.is_empty() || selected_indices.contains(&idx) {
            continue;
        }
        if is_high_signal_code_or_log_line(t) {
            selected_indices.push(idx);
            if selected_indices.len() >= 8 {
                break;
            }
        }
    }
    for (idx, line) in lines.iter().enumerate().rev() {
        if !line.trim().is_empty() && !selected_indices.contains(&idx) {
            selected_indices.push(idx);
            if selected_indices.len() >= 10 {
                break;
            }
        }
    }
    selected_indices.sort_unstable();
    selected_indices.dedup();

    let mut out = String::new();
    out.push_str(fence);
    out.push_str(lang);
    out.push('\n');
    let mut prev_idx: Option<usize> = None;
    for &idx in &selected_indices {
        if let Some(p) = prev_idx
            && idx > p + 1
        {
            out.push_str(&format!("… [{} lines omitted]\n", idx - p - 1));
        }
        out.push_str(&clip_line_chars(lines[idx].trim_end(), 140));
        out.push('\n');
        prev_idx = Some(idx);
    }
    let omitted = lines.len().saturating_sub(selected_indices.len());
    if omitted > 0 && !out.contains("lines omitted]") {
        out.push_str(&format!("… [block summarized: {omitted} lines omitted]\n"));
    }
    out.push_str(fence);
    out
}

fn score_prose_line(line: &str, idx: usize, total: usize, prev_was_blank: bool) -> u32 {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return 0;
    }
    let mut score = 10u32;
    // Headings & section anchors across the entire document.
    if trimmed.starts_with('#') {
        score += 100;
    }
    // Opening & closing lines carry problem statement and final resolution.
    if idx < 2 || idx + 2 >= total {
        score += 45;
    }
    // Topic sentences of new paragraphs/sections.
    if prev_was_blank {
        score += 20;
    }
    // Bullet / numbered conclusions or structured summaries.
    if trimmed.starts_with("- ") || trimmed.starts_with("* ") || trimmed.starts_with("1.") || trimmed.starts_with("2.") || trimmed.starts_with("3.") {
        score += 25;
    }
    if trimmed.starts_with("[json ") || trimmed.starts_with("```") {
        score += 35;
    }
    // Concrete technical artifacts (inline code, paths, commands, root-cause/fix signals).
    if trimmed.contains('`') || trimmed.contains('/') || trimmed.contains("::") {
        score += 22;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("error")
        || lower.contains("fix")
        || lower.contains("root cause")
        || lower.contains("because")
        || lower.contains("solution")
        || lower.contains("decision")
        || lower.contains("warning")
        || trimmed.contains("原因")
        || trimmed.contains("修复")
        || trimmed.contains("结论")
        || trimmed.contains("决定")
        || trimmed.contains("方案")
        || trimmed.contains("注意")
    {
        score += 35;
    }
    score
}

/// Structure-aware extractive distillation for long messages: selects the highest-signal lines
/// (headings, JSON summaries, errors, root causes, file paths, commands, bullets, and section
/// openings/conclusions) across the ENTIRE text and emits them in original document order rather
/// than blindly slicing head+tail and losing the middle.
fn distill_long_text(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_owned();
    }
    let lines: Vec<&str> = trimmed.lines().collect();
    if lines.len() <= 2 {
        let cut: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
        return format!("{cut}…");
    }

    let mut scored: Vec<(usize, u32, usize)> = Vec::with_capacity(lines.len());
    let mut prev_blank = true;
    for (idx, line) in lines.iter().enumerate() {
        let s = score_prose_line(line, idx, lines.len(), prev_blank);
        let len = line.chars().count();
        prev_blank = line.trim().is_empty();
        if s > 0 {
            scored.push((idx, s, len));
        }
    }
    // Sort by highest signal first, breaking ties by earlier position.
    scored.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let mut chosen: Vec<usize> = Vec::new();
    let mut used_chars = 0usize;
    let budget = max_chars.saturating_sub(24);
    for (idx, _, len) in scored {
        let cost = len + 1;
        if used_chars + cost > budget && !chosen.is_empty() {
            continue;
        }
        chosen.push(idx);
        used_chars += cost;
        if used_chars >= budget {
            break;
        }
    }
    chosen.sort_unstable();

    let mut out = String::with_capacity(max_chars.min(trimmed.len()));
    let mut prev_idx: Option<usize> = None;
    for idx in chosen {
        if let Some(p) = prev_idx
            && idx > p + 1
        {
            out.push_str("…\n");
        }
        out.push_str(lines[idx]);
        out.push('\n');
        prev_idx = Some(idx);
    }
    let res = out.trim();
    if res.chars().count() > max_chars {
        let cut: String = res.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{cut}…")
    } else {
        res.to_owned()
    }
}

fn clean_message_structure(raw: &str) -> String {
    let cleaned_ansi = strip_ansi_escapes(raw);
    let raw_lines: Vec<&str> = cleaned_ansi.lines().collect();
    let mut out = String::with_capacity(cleaned_ansi.len().min(8192));
    let mut prev_blank = false;
    let mut i = 0usize;

    while i < raw_lines.len() {
        let line = raw_lines[i].trim_end();
        let trimmed = line.trim();

        if trimmed.is_empty() {
            if !prev_blank && !out.is_empty() {
                out.push('\n');
                prev_blank = true;
            }
            i += 1;
            continue;
        }
        prev_blank = false;

        // 1. Fenced code / JSON / diff / log blocks.
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            let fence = &trimmed[..3];
            let lang = trimmed[3..].trim();
            let mut block = Vec::new();
            i += 1;
            while i < raw_lines.len() {
                let inner = raw_lines[i].trim_end();
                if inner.trim().starts_with(fence) {
                    i += 1;
                    break;
                }
                block.push(inner);
                i += 1;
            }
            out.push_str(&compress_fenced_block(fence, lang, &block));
            out.push('\n');
            continue;
        }

        // 2. Base64 / data URI / dense token blobs.
        if trimmed.len() > 240 && trimmed.contains("data:image/") {
            out.push_str("[image omitted]\n");
            i += 1;
            continue;
        }
        if looks_like_dense_blob(trimmed) {
            out.push_str(&format!("[blob omitted: {}]\n", format_byte_size(trimmed.len())));
            i += 1;
            continue;
        }

        // 3. Single-line large JSON payloads outside code fences.
        if (trimmed.starts_with('{') || trimmed.starts_with('[')) && trimmed.len() > 220 {
            if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                out.push_str(&summarize_json_value(&val, trimmed.len()));
                out.push('\n');
                i += 1;
                continue;
            }
            out.push_str(&clip_line_chars(trimmed, 180));
            out.push('\n');
            i += 1;
            continue;
        }

        // 4. Multi-line raw JSON blocks outside fences (`{` or `[` on its own line).
        if trimmed == "{" || trimmed == "[" {
            let close = if trimmed == "{" { "}" } else { "]" };
            let mut end = None;
            let scan_limit = (i + 200).min(raw_lines.len());
            for (j, candidate) in raw_lines.iter().enumerate().take(scan_limit).skip(i + 1) {
                if candidate.trim() == close {
                    end = Some(j);
                    break;
                }
            }
            if let Some(end_idx) = end
                && end_idx - i >= 6
            {
                let joined = raw_lines[i..=end_idx].join("\n");
                if joined.len() > 260 {
                    if let Ok(val) = serde_json::from_str::<Value>(&joined) {
                        out.push_str(&summarize_json_value(&val, joined.len()));
                        out.push('\n');
                        i = end_idx + 1;
                        continue;
                    }
                }
            }
        }

        out.push_str(&clip_line_chars(line, 280));
        out.push('\n');
        i += 1;
    }

    out.trim().to_owned()
}

pub(crate) fn compact_message(raw: &str, max_chars: usize) -> String {
    let cleaned = clean_message_structure(raw);
    distill_long_text(&cleaned, max_chars)
}

fn parse_presummary_response(raw: &str) -> Option<HashMap<String, String>> {
    let parsed = json_repair::parse_and_validate(raw, "ThoughtReverie pre-summary invalid", |val| {
        let items = if let Some(obj) = json_repair::unwrap_plan_object(val, &["summaries", "items"]) {
            json_repair::get_field(obj, &["summaries", "items"])
                .and_then(Value::as_array)
                .cloned()
                .ok_or_else(|| "missing summaries array".to_owned())?
        } else if let Some(arr) = val.as_array() {
            arr.clone()
        } else {
            return Err("expected summaries envelope".to_owned());
        };
        let mut out = HashMap::new();
        for item in items {
            let Some(map) = item.as_object() else { continue };
            let id = json_repair::value_to_text(json_repair::get_field(map, &["taskId", "task_id", "id"]));
            let summary = json_repair::value_to_text(json_repair::get_field(map, &["summary", "digest", "text"]));
            if !id.is_empty() && !summary.is_empty() {
                out.insert(id, summary);
            }
        }
        if out.is_empty() {
            return Err("no valid pre-summary entries".to_owned());
        }
        Ok((out, Vec::new()))
    })
    .ok()?;
    Some(parsed.plan)
}

fn read_manifest_capped(path: &Path, max_bytes: u64) -> Option<String> {
    use std::io::Read;
    let file = std::fs::File::open(path).ok()?;
    let mut buf = String::new();
    file.take(max_bytes).read_to_string(&mut buf).ok()?;
    Some(buf)
}

fn push_stack_item(out: &mut Vec<String>, seen: &mut HashSet<String>, raw: &str, max_items: usize) {
    if out.len() >= max_items {
        return;
    }
    let trimmed = raw.trim().trim_matches(|c| matches!(c, '"' | '\'' | ',' | ';'));
    if trimmed.len() < 2 || trimmed.len() > 48 {
        return;
    }
    let lower = trimmed.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "node" | "npm" | "pnpm" | "yarn" | "pip" | "setuptools" | "wheel" | "hatchling" | "poetry-core"
    ) || lower.starts_with("@types/")
    {
        return;
    }
    if seen.insert(lower) {
        out.push(trimmed.to_owned());
    }
}

fn has_unquoted_close_bracket(line: &str) -> bool {
    let mut in_single = false;
    let mut in_double = false;
    for ch in line.chars() {
        match ch {
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            ']' if !in_single && !in_double => return true,
            _ => {}
        }
    }
    false
}

/// Inspects standard dependency manifests in a project root and common monorepo subdirectories
/// (bounded, read-only, never panics) so ThoughtReverie knows the active language/framework/library
/// combinations (e.g. `fastapi` + `sqlalchemy`, `three` + `react` + `vite`, `tokio` + `duckdb`)
/// and triggers reusable tech-stack knowledge distillation rather than ephemeral bug-fix changelogs.
fn detect_project_tech_stack(root: &Path) -> Vec<String> {
    const MAX_BYTES: u64 = 32 * 1024;
    const MAX_ITEMS: usize = 24;
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    let mut dirs_to_scan: Vec<PathBuf> = vec![root.to_path_buf()];
    for sub in ["backend", "frontend", "server", "client", "api", "web", "app"] {
        let p = root.join(sub);
        if p.is_dir() {
            dirs_to_scan.push(p);
        }
    }
    for container in ["src", "apps", "packages"] {
        let container_dir = root.join(container);
        if let Ok(rd) = std::fs::read_dir(&container_dir) {
            let mut added = 0usize;
            for entry in rd.flatten() {
                let p = entry.path();
                if !p.is_dir() {
                    continue;
                }
                let has_manifest = ["pyproject.toml", "requirements.txt", "package.json", "Cargo.toml", "go.mod", "pom.xml", "build.gradle", "build.gradle.kts"]
                    .iter()
                    .any(|m| p.join(m).is_file());
                if has_manifest {
                    dirs_to_scan.push(p);
                    added += 1;
                    if added >= 4 {
                        break;
                    }
                }
            }
        }
    }

    for dir in dirs_to_scan {
        if out.len() >= MAX_ITEMS {
            break;
        }
        detect_manifests_in_dir(&dir, MAX_BYTES, MAX_ITEMS, &mut out, &mut seen);
    }

    out
}

fn detect_manifests_in_dir(
    root: &Path,
    max_bytes: u64,
    max_items: usize,
    out: &mut Vec<String>,
    seen: &mut HashSet<String>,
) {
    // 1. Python: pyproject.toml & requirements.txt
    if let Some(text) = read_manifest_capped(&root.join("pyproject.toml"), max_bytes) {
        push_stack_item(out, seen, "python", max_items);
        let mut in_deps_array = false;
        let mut in_deps_table = false;
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if trimmed.starts_with('[') && !in_deps_array {
                let lower = trimmed.to_ascii_lowercase();
                in_deps_table = lower.contains("dependencies]");
                continue;
            }
            if !in_deps_array && trimmed.starts_with("dependencies") && trimmed.contains('[') {
                in_deps_array = !has_unquoted_close_bracket(trimmed);
                if let Some(rest) = trimmed.split_once('[').map(|(_, r)| r) {
                    for part in rest.split(',') {
                        let name = part
                            .trim()
                            .trim_matches(|c| matches!(c, '"' | '\'' | ']' | '['))
                            .split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
                            .next()
                            .unwrap_or("");
                        push_stack_item(out, seen, name, max_items);
                    }
                }
                continue;
            }
            if in_deps_array {
                if has_unquoted_close_bracket(trimmed) {
                    in_deps_array = false;
                }
                for part in trimmed.split(',') {
                    let name = part
                        .trim()
                        .trim_matches(|c| matches!(c, '"' | '\'' | ']' | '['))
                        .split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
                        .next()
                        .unwrap_or("");
                    push_stack_item(out, seen, name, max_items);
                }
            } else if in_deps_table && let Some((k, _)) = trimmed.split_once('=') {
                push_stack_item(out, seen, k, max_items);
            }
        }
    }
    for req_file in ["requirements.txt", "requirements-dev.txt"] {
        if let Some(text) = read_manifest_capped(&root.join(req_file), max_bytes) {
            push_stack_item(out, seen, "python", max_items);
            for line in text.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('-') {
                    continue;
                }
                let name = trimmed
                    .split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
                    .next()
                    .unwrap_or("");
                push_stack_item(out, seen, name, max_items);
            }
        }
    }

    // 2. JavaScript / TypeScript: package.json
    if let Some(text) = read_manifest_capped(&root.join("package.json"), max_bytes)
        && let Ok(val) = serde_json::from_str::<Value>(&text)
    {
        for section in ["dependencies", "peerDependencies", "devDependencies"] {
            if let Some(obj) = val.get(section).and_then(Value::as_object) {
                for key in obj.keys() {
                    push_stack_item(out, seen, key, max_items);
                }
            }
        }
    }

    // 3. Rust: Cargo.toml (skip local `path =` internal workspace crates so third-party stack stands out)
    if let Some(text) = read_manifest_capped(&root.join("Cargo.toml"), max_bytes) {
        push_stack_item(out, seen, "rust", max_items);
        let mut in_deps = false;
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if trimmed.starts_with('[') {
                let lower = trimmed.to_ascii_lowercase();
                in_deps = lower == "[dependencies]"
                    || lower == "[workspace.dependencies]"
                    || lower == "[dev-dependencies]";
                continue;
            }
            if in_deps && let Some((k, v)) = trimmed.split_once('=') {
                if v.contains("path =") || v.contains("path=") {
                    continue;
                }
                let name = k.trim().split('.').next().unwrap_or("");
                push_stack_item(out, seen, name, max_items);
            }
        }
    }

    // 4. Go: go.mod
    if let Some(text) = read_manifest_capped(&root.join("go.mod"), max_bytes) {
        push_stack_item(out, seen, "go", max_items);
        let mut in_require = false;
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("require (") {
                in_require = true;
                continue;
            }
            if in_require && trimmed.starts_with(')') {
                in_require = false;
                continue;
            }
            let dep = if in_require {
                trimmed.split_whitespace().next()
            } else if let Some(rest) = trimmed.strip_prefix("require ") {
                rest.split_whitespace().next()
            } else {
                None
            };
            if let Some(mod_path) = dep
                && !trimmed.contains("// indirect")
                && let Some(short) = mod_path.rsplit('/').find(|seg| !seg.starts_with('v') || seg.len() > 3)
            {
                push_stack_item(out, seen, short, max_items);
            }
        }
    }

    // 5. Java / Kotlin: pom.xml or build.gradle(.kts)
    for manifest in ["pom.xml", "build.gradle", "build.gradle.kts"] {
        if let Some(text) = read_manifest_capped(&root.join(manifest), max_bytes) {
            let lower = text.to_ascii_lowercase();
            for marker in [
                "spring-boot",
                "spring-web",
                "hibernate",
                "mybatis",
                "ktor",
                "quarkus",
                "micronaut",
                "netty",
                "grpc",
                "kafka",
                "redis",
            ] {
                if lower.contains(marker) {
                    push_stack_item(out, seen, marker, max_items);
                }
            }
        }
    }
}

/// Identifies reusable framework + library integration pairs from scanned project manifests and
/// conversation digests, skipping pairs already covered by existing Shared Memory entries.
fn build_tech_stack_research_topics(
    projects: &BTreeMap<String, ScannedProject>,
    sessions: &[ScannedSession],
    compared_memories: &[ReverieComparedMemory],
) -> Vec<TechStackResearchTopic> {
    const CURATED_PAIRS: &[(&str, &str, &[&str])] = &[
        (
            "fastapi",
            "sqlalchemy",
            &[
                "How to integrate SQLAlchemy with FastAPI?",
                "How should SQLAlchemy session management and dependency injection be structured in FastAPI?",
            ],
        ),
        (
            "fastapi",
            "alembic",
            &["How to configure Alembic migrations with FastAPI and SQLAlchemy?"],
        ),
        (
            "fastapi",
            "pydantic",
            &["How to structure Pydantic schemas, ORM models, and validation in FastAPI?"],
        ),
        (
            "django",
            "celery",
            &["How to integrate Celery background tasks and transaction hooks with Django?"],
        ),
        (
            "react",
            "vite",
            &["How to structure React + Vite build, HMR, and code-splitting configuration?"],
        ),
        (
            "react",
            "zustand",
            &["How to manage sliced state, selectors, and subscriptions with Zustand in React?"],
        ),
        (
            "three",
            "rapier",
            &["How to synchronize Three.js scene transforms with Rapier physics bodies and colliders?"],
        ),
        (
            "tauri",
            "react",
            &["How to structure Tauri IPC commands, events, and React state cleanly?"],
        ),
        (
            "salvo",
            "tokio",
            &["How to structure Salvo routers, middleware, and shared async state with Tokio?"],
        ),
        (
            "rust",
            "duckdb",
            &["How to manage embedded DuckDB connections, write serialization, and memory limits in Rust?"],
        ),
        (
            "tokio",
            "sqlx",
            &["How to manage SQLx connection pools, transactions, and compile-time queries in Tokio?"],
        ),
        (
            "spring-boot",
            "hibernate",
            &["How to manage Hibernate session lifecycle, transactions, and N+1 queries in Spring Boot?"],
        ),
        (
            "next",
            "prisma",
            &["How to manage PrismaClient singleton pooling and server actions in Next.js?"],
        ),
    ];

    const PRIMARY_FRAMEWORKS: &[&str] = &[
        "fastapi", "django", "flask", "react", "vue", "next", "svelte", "tauri", "salvo", "axum",
        "actix-web", "gin", "echo", "spring-boot", "express", "nestjs", "three",
    ];
    const COMPANION_LIBS: &[&str] = &[
        "sqlalchemy", "alembic", "sqlmodel", "pydantic", "celery", "prisma", "drizzle-orm",
        "typeorm", "duckdb", "sqlx", "diesel", "sea-orm", "redis", "kafka", "rapier", "vite",
        "zustand", "hibernate", "mybatis", "vitest", "playwright",
    ];

    let existing_keys_lower: Vec<String> = compared_memories
        .iter()
        .map(|m| m.key.to_ascii_lowercase())
        .collect();
    let is_already_covered = |a: &str, b: &str| -> bool {
        let a_norm = a.replace('-', "_");
        let b_norm = b.replace('-', "_");
        existing_keys_lower.iter().any(|k| {
            (k.contains(a) || k.contains(&a_norm)) && (k.contains(b) || k.contains(&b_norm))
        })
    };

    let mut out = Vec::new();
    let mut emitted_pairs = HashSet::new();

    for project in projects.values() {
        let mut stack_set: HashSet<String> = project
            .tech_stack
            .iter()
            .map(|s| s.to_ascii_lowercase())
            .collect();
        // Also pick up well-known framework/library mentions from this project's recent chats.
        for s in sessions.iter().filter(|s| s.project_key == project.project_key) {
            let hay = format!("{} {}", s.title, s.digest).to_ascii_lowercase();
            for kw in PRIMARY_FRAMEWORKS.iter().chain(COMPANION_LIBS.iter()) {
                if hay.contains(kw) {
                    stack_set.insert((*kw).to_owned());
                }
            }
        }
        // Normalize scoped Rapier packages (e.g. `@dimforge/rapier3d-compat` -> `rapier`).
        if stack_set.iter().any(|s| s.contains("rapier")) {
            stack_set.insert("rapier".into());
        }
        if stack_set.iter().any(|s| s.contains("tauri")) {
            stack_set.insert("tauri".into());
        }

        let mut push_pair = |primary: &str, companion: &str, questions: Vec<String>| {
            if out.len() >= 4 {
                return;
            }
            let pair_key = format!("{primary}::{companion}");
            if emitted_pairs.contains(&pair_key) || is_already_covered(primary, companion) {
                return;
            }
            emitted_pairs.insert(pair_key);
            out.push(TechStackResearchTopic {
                project_name: project.project_name.clone(),
                primary: primary.to_owned(),
                companion: companion.to_owned(),
                query: format!("{primary} {companion} best practices integration usage"),
                suggested_questions: questions,
            });
        };

        for &(p, c, qs) in CURATED_PAIRS {
            if stack_set.contains(p) && stack_set.contains(c) {
                push_pair(p, c, qs.iter().map(|s| (*s).to_owned()).collect());
            }
        }

        for &p in PRIMARY_FRAMEWORKS {
            if !stack_set.contains(p) {
                continue;
            }
            for &c in COMPANION_LIBS {
                if p != c && stack_set.contains(c) {
                    push_pair(
                        p,
                        c,
                        vec![format!(
                            "How to use {c} cleanly with {p} (lifecycle, configuration, and common pitfalls)?"
                        )],
                    );
                }
            }
        }
    }

    out
}

/// Detects legacy `origin=auto` memories that look like already-fixed bug recaps or transient
/// current-state snapshots so ThoughtReverie can refactor them into reusable knowledge or prune them.
fn looks_like_ephemeral_status_memory(key: &str, content: &str) -> bool {
    let text = format!("{key} {content}").to_ascii_lowercase();
    let ephemeral_markers = [
        "and how is it fixed",
        "and how was it fixed",
        "was fixed by",
        "has been fixed",
        "is now fixed",
        "bug was fixed",
        "why did ",
        "what changed in ",
        "today's fix",
        "already fixed",
        "已修复",
        "本次修改",
    ];
    ephemeral_markers.iter().any(|m| text.contains(m))
}

fn build_presummary_prompts(batch: &[(usize, &ScannedSession)]) -> (String, String) {
    let system = "You are a technical note-taker pre-summarizing long coding agent sessions for ThoughtReverie.\n\
         Distill each oversized session into a dense, factual summary so the downstream meditation step \
         can extract **reusable, transferable technical knowledge** without wasting tokens.\n\
         RULES:\n\
         - Prioritize preserving: frameworks/libraries and cross-library integration patterns used (e.g., FastAPI + SQLAlchemy, \
           Three.js shaders, DuckDB concurrency), reusable API/lifecycle/architecture recipes, generalizable pitfalls & root causes, \
           and durable build/test workflows.\n\
         - De-emphasize or drop: one-off bug status narratives, transient PR changelogs, chatter, retries, raw logs, verbose code dumps.\n\
         - Keep each summary concise (~400-800 chars, plain text or compact bullets).\n\
         - Respond ONLY with a single valid JSON object (no prose outside JSON):\n\
         {\"summaries\": [{\"taskId\": \"<taskId>\", \"summary\": \"...\"}]}"
        .to_owned();

    let mut user = String::from("## Oversized Sessions to Summarize\n");
    for (_, s) in batch {
        let transcript = s.oversized_transcript.as_deref().unwrap_or(&s.digest);
        user.push_str(&format!(
            "\n### taskId=`{}` | title=\"{}\" | project=`{}` | agent=`{}`\n{}\n",
            s.task_id, s.title, s.project_name, s.provider, transcript
        ));
    }
    (system, user)
}

async fn presummarize_oversized_sessions(
    host: &dyn ReverieHost,
    origin_window: Option<&str>,
    config: &ReverieConfig,
    sessions: &mut [ScannedSession],
    live_detail: &Arc<Mutex<ReverieRunDetail>>,
    cancel: &CancellationToken,
    on_phase: &impl Fn(ReveriePhase, String),
) -> IdeResult<(Option<u64>, Option<u64>)> {
    let oversized_indices: Vec<usize> = sessions
        .iter()
        .enumerate()
        .filter(|(_, s)| s.oversized_transcript.is_some())
        .map(|(i, _)| i)
        .collect();
    if oversized_indices.is_empty() {
        return Ok((None, None));
    }

    let started = now_ms();
    {
        let mut d = live_detail.lock();
        d.steps.push(ReverieExecutionStep {
            id: "presummarize".into(),
            phase: ReveriePhase::Scanning,
            kind: "llm_presummarize".into(),
            title: format!("Pre-summarize {} oversized session(s)", oversized_indices.len()),
            status: "running".into(),
            started_ms: started,
            duration_ms: 0,
            summary: format!("Distilling {} long chat(s) before final meditation…", oversized_indices.len()),
            detail: None,
        });
    }
    on_phase(
        ReveriePhase::Scanning,
        format!("Pre-summarizing {} oversized conversation(s)…", oversized_indices.len()),
    );

    // Group oversized sessions into at most `MAX_PRESUMMARY_BATCHES` bounded calls so we minimize
    // per-call system prompt overhead (especially important for AgentProxy mode).
    let mut batches: Vec<Vec<usize>> = Vec::new();
    let mut current: Vec<usize> = Vec::new();
    let mut current_chars = 0usize;
    for idx in oversized_indices {
        let len = sessions[idx]
            .oversized_transcript
            .as_deref()
            .map(str::len)
            .unwrap_or(0);
        if !current.is_empty() && current_chars + len > MAX_PRESUMMARY_BATCH_CHARS {
            batches.push(std::mem::take(&mut current));
            current_chars = 0;
            if batches.len() >= MAX_PRESUMMARY_BATCHES {
                break;
            }
        }
        current.push(idx);
        current_chars += len;
    }
    if !current.is_empty() && batches.len() < MAX_PRESUMMARY_BATCHES {
        batches.push(current);
    }

    let api_key = host.get_secret(SECRET_API_KEY);
    let mut total_in: Option<u64> = None;
    let mut total_out: Option<u64> = None;
    let mut distilled_count = 0usize;
    let mut detail_lines: Vec<String> = Vec::new();
    let mut fallback_notes: Vec<String> = Vec::new();

    for batch_indices in batches {
        if cancel.is_cancelled() {
            return Err(IdeError::new(ErrorKind::Cancelled, "meditation cancelled"));
        }
        let refs: Vec<(usize, &ScannedSession)> = batch_indices.iter().map(|&i| (i, &sessions[i])).collect();
        let (sys, usr) = build_presummary_prompts(&refs);
        let max_tok = config.max_output_tokens.min(2048).max(512);
        match call_meditation_model(
            host,
            origin_window,
            config,
            api_key.clone(),
            &sys,
            &usr,
            max_tok,
            120,
            cancel,
        )
        .await
        {
            Ok(resp) => {
                total_in = add_opt_tokens(total_in, resp.input_tokens);
                total_out = add_opt_tokens(total_out, resp.output_tokens);
                if let Some(map) = parse_presummary_response(&resp.text) {
                    for &idx in &batch_indices {
                        let tid = sessions[idx].task_id.clone();
                        if let Some(summary) = map.get(&tid) {
                            let before_chars = sessions[idx]
                                .oversized_transcript
                                .as_deref()
                                .map(|t| t.chars().count())
                                .unwrap_or(0);
                            let bounded = distill_long_text(summary, config.max_chars_per_session as usize);
                            let after_chars = bounded.chars().count();
                            sessions[idx].digest = format!("[Pre-summarized session digest]\n{bounded}");
                            sessions[idx].oversized_transcript = None;
                            distilled_count += 1;
                            detail_lines.push(format!(
                                "- `{}` ({}): {} -> {} chars",
                                sessions[idx].title, tid, before_chars, after_chars
                            ));
                        }
                    }
                } else {
                    fallback_notes.push("Pre-summary output was not valid JSON; kept local extractive digest.".into());
                }
            }
            Err(err) if err.kind == ErrorKind::Cancelled => return Err(err),
            Err(err) => {
                tracing::warn!(%err, "ThoughtReverie pre-summarization failed; falling back to local extractive digest");
                fallback_notes.push(format!("Pre-summary skipped ({}); kept local extractive digest.", err.message));
            }
        }
    }

    // Drop any remaining raw transcripts so they don't occupy memory during meditation.
    for s in sessions.iter_mut() {
        s.oversized_transcript = None;
    }

    let finished = now_ms();
    let updated_sources = to_context_sources(sessions);
    {
        let mut d = live_detail.lock();
        d.sources = updated_sources;
        if let Some(step) = d.steps.iter_mut().find(|s| s.id == "presummarize") {
            step.duration_ms = (finished - started).max(0.0) as u64;
            if distilled_count > 0 {
                step.status = "completed".into();
                let tok = match (total_in, total_out) {
                    (Some(i), Some(o)) => format!(" · {i} in / {o} out tokens"),
                    _ => String::new(),
                };
                step.summary = format!("Distilled {distilled_count} oversized session(s){tok}");
                let mut lines = detail_lines;
                lines.extend(fallback_notes);
                step.detail = (!lines.is_empty()).then(|| lines.join("\n"));
            } else {
                step.status = "skipped".into();
                step.summary = fallback_notes
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "Kept local extractive digest".into());
                step.detail = (!fallback_notes.is_empty()).then(|| fallback_notes.join("\n"));
            }
        }
    }

    Ok((total_in, total_out))
}

fn assemble_comparison_context(
    host: &dyn ReverieHost,
    config: &ReverieConfig,
    projects: BTreeMap<String, ScannedProject>,
    sessions: Vec<ScannedSession>,
    total_messages: u32,
    new_messages: u32,
    next_watermarks: HashMap<String, f64>,
) -> IdeResult<ComparisonContext> {
    let mut memories_section = String::new();
    let mut memories_compared = 0u32;
    let mut compared_memories = Vec::new();

    if config.include_memory_comparison {
        let repo = ide_store::memory::MemoryRepo::new(ide_store::memory_store(host.data_dir()));
        let all = repo.list(None, true).unwrap_or_default();
        let relevant_keys: HashSet<&str> = projects
            .keys()
            .map(String::as_str)
            .chain(std::iter::once(ide_store::memory::GLOBAL_PROJECT_KEY))
            .collect();
        // Prioritize memories from active/scanned projects + global first; in cross-window
        // AllProjects mode also include remaining shared memories while budget allows.
        let mut ordered = all;
        if config.scope == ReverieScope::AllProjects {
            ordered.sort_by_key(|r| if relevant_keys.contains(r.project_key.as_str()) { 0u8 } else { 1u8 });
        } else {
            ordered.retain(|r| relevant_keys.contains(r.project_key.as_str()));
        }
        let budget = MAX_MEMORY_COMPARISON_CHARS;
        for row in ordered {
            let scope_kind = if row.project_key == ide_store::memory::GLOBAL_PROJECT_KEY {
                "global".to_owned()
            } else {
                "project".to_owned()
            };
            let scope_tag = if row.project_key == ide_store::memory::GLOBAL_PROJECT_KEY {
                "global".to_owned()
            } else {
                format!("project:{} ({})", row.project_key, row.project_name)
            };
            let stale_flag = if !row.origin.eq_ignore_ascii_case("manual")
                && looks_like_ephemeral_status_memory(&row.key, &row.content)
            {
                " | [stale-status-candidate: refactor into general reusable Q&A or delete]"
            } else {
                ""
            };
            let entry = format!(
                "- key=`{}` | scope={} | origin={} | author={} | tags=[{}]{}\n  {}\n",
                row.key,
                scope_tag,
                row.origin,
                row.author,
                row.tags.join(", "),
                stale_flag,
                compact_message(&row.content, MAX_COMPARISON_SNIPPET_CHARS).replace('\n', "\n  "),
            );
            if memories_section.len() + entry.len() > budget {
                break;
            }
            memories_section.push_str(&entry);
            compared_memories.push(ReverieComparedMemory {
                key: row.key,
                scope: scope_kind,
                project_name: if row.project_key == ide_store::memory::GLOBAL_PROJECT_KEY {
                    "Global".to_owned()
                } else {
                    row.project_name
                },
                origin: row.origin,
                author: row.author,
            });
            memories_compared += 1;
        }
    }

    let mut wiki_section = String::new();
    let mut wiki_pages_compared = 0u32;
    let mut compared_wiki = Vec::new();

    if config.include_wiki_comparison {
        let wiki = host.wiki();
        let mut spaces: Vec<(String, String)> = vec![("global".into(), "Global".into())];
        for p in projects.values() {
            spaces.push((format!("project:{}", p.project_key), p.project_name.clone()));
        }
        let budget = MAX_WIKI_COMPARISON_CHARS;
        let query_terms: String = sessions
            .iter()
            .take(5)
            .map(|s| s.title.as_str())
            .collect::<Vec<_>>()
            .join(" ");

        for (space_id, space_label) in spaces {
            let Ok(pages) = wiki.index(&space_id) else {
                continue;
            };
            if pages.is_empty() {
                continue;
            }
            let header = format!("\n### Wiki space `{space_id}` ({space_label})\n");
            if wiki_section.len() + header.len() > budget {
                break;
            }
            wiki_section.push_str(&header);
            for p in pages.iter().filter(|p| p.kind != "schema").take(40) {
                let line = format!("- [[{}]] (kind={}, id={}) — {}\n", p.title, p.kind, p.id, p.summary);
                if wiki_section.len() + line.len() > budget {
                    break;
                }
                wiki_section.push_str(&line);
                compared_wiki.push(ReverieComparedWiki {
                    space: space_id.clone(),
                    page_id: p.id.clone(),
                    title: p.title.clone(),
                    kind: p.kind.clone(),
                });
                wiki_pages_compared += 1;
            }
            // Pull top matching snippets for tighter deduplication/update accuracy.
            if !query_terms.trim().is_empty()
                && let Ok(hits) = wiki.search(&space_id, &query_terms, None, 4)
            {
                for hit in hits {
                    if let Ok(Some(page)) = wiki.page(&hit.page_id) {
                        let excerpt = format!(
                            "  > Excerpt of [[{}]] (rev {}): {}\n",
                            page.title,
                            page.rev,
                            compact_message(&page.body, MAX_COMPARISON_SNIPPET_CHARS).replace('\n', " ")
                        );
                        if wiki_section.len() + excerpt.len() > budget {
                            break;
                        }
                        wiki_section.push_str(&excerpt);
                    }
                }
            }
        }
    }

    let stack_topics = build_tech_stack_research_topics(&projects, &sessions, &compared_memories);

    Ok(ComparisonContext {
        projects,
        sessions,
        total_messages,
        new_messages,
        memories_section,
        memories_compared,
        compared_memories,
        wiki_section,
        wiki_pages_compared,
        compared_wiki,
        stack_topics,
        stack_references: Vec::new(),
        next_watermarks,
    })
}

fn build_meditation_prompts(config: &ReverieConfig, ctx: &ComparisonContext) -> (String, String) {
    let mut system = String::from(
        "You are **ThoughtReverie**, a background dreaming and knowledge-consolidation agent inside ThoughtWorks IDE.\n\
         You do NOT chat with users directly. Your purpose is to meditate on recent unarchived agent conversations \
         (together with each project's detected tech stack), compare them against existing Shared Memory and LLM Wiki pages, \
         and distill **reusable, transferable technical knowledge** that coding agents can apply across future tasks and projects.\n\n\
         CLASSIFICATION RULES:\n\
         1. **Shared Memory (`memoryOps`) — Reusable General & Tech-Stack Q&A Knowledge**:\n\
            - **Core Goal (Reusable > Ephemeral)**: Store **general, repeatable engineering knowledge** triggered by the project's \
              tech stack and real work—especially framework/library usage, cross-library integration patterns, lifecycle/session/concurrency \
              management, API recipes, and transferable pitfalls.\n\
              Example: if a project uses FastAPI + SQLAlchemy and a session works on DB access, distill reusable Q&As such as \
              \"How to integrate SQLAlchemy with FastAPI?\" or \"How should SQLAlchemy session lifecycle and dependency injection be managed in FastAPI?\" \
              — NOT \"What bug did we fix in `orders.py` today?\"\n\
            - **STRICT ANTI-EPHEMERAL / ANTI-CHANGELOG FILTER (DO NOT store in Shared Memory)**:\n\
              * Do NOT record already-fixed one-off project bugs, symptom postmortems, or PR/session changelogs \
                (e.g., \"Why did feature X fail before?\", \"What changed in file Y?\", \"Bug Z was fixed by tweaking threshold T\"). \
                Once a bug is fixed, a historical status Q&A has zero reuse value.\n\
              * When a bug fix reveals a **general library/framework/platform pitfall or reusable technique**, abstract it into a \
                timeless \"How to / Best practice / Pitfall\" Q&A stripped of one-off incident narrative.\n\
              * Do NOT store current feature implementation snapshots (e.g. \"How is feature X currently implemented in project Y?\") \
                in Shared Memory—put codebase/subsystem documentation in LLM Wiki (`wikiOps`) instead.\n\
              * If a conversation only contains a one-off project tweak with no reusable knowledge, emit NO `memoryOp` for it.\n\
            - **Scope Selection (`global` vs `project`)**:\n\
              * Prefer `\"scope\": \"global\"` (`\"projectKey\": \"__global__\"`) for **cross-project reusable knowledge**: \
                framework/library usage, stack integration patterns (e.g., FastAPI + SQLAlchemy, React + Vite, Three.js + WebGL2, \
                Rust + DuckDB), language idioms, and general engineering/debugging patterns.\n\
              * Reserve `\"scope\": \"project\"` strictly for durable, repeatedly needed repository-level workflows or contracts \
                (e.g., build/test/codegen commands, stable internal extension APIs, explicit user preferences)—never one-off bug reports.\n\
            - **Formatting & Hygiene**:\n\
              * ALWAYS formulate each memory as a crisp, searchable Question & Answer (`question` + `answer`) framed in present-tense \
                how-to / best-practice form, plus a concise `generalizability` note stating which stack/context it applies to.\n\
              * Reuse an existing `key` to refine/update overlapping memory instead of creating duplicates.\n\
              * When reviewing `Existing Shared Memory`, if an existing `origin=auto` entry is purely an ephemeral already-fixed bug \
                narrative or changelog with no reusable guidance, either refactor it into a general reusable Q&A or `delete` it; \
                NEVER delete `origin=manual` memories.\n\
              * Use descriptive, stack-oriented snake_case keys WITHOUT redundant `qa_` or tier prefixes \
                (e.g., `fastapi_sqlalchemy_session_management`, `threejs_onbeforecompile_chaining`, \
                `duckdb_write_serialization`).\n\n\
         2. **LLM Wiki (`wikiOps`) — Project Architecture & Substantial Long-Form Docs**:\n\
            - Put project-specific architectural overviews, subsystem maps, data schemas, design trade-offs, and multi-section guides \
              into LLM Wiki (keeping Shared Memory focused on reusable knowledge).\n\
            - Compare against existing Wiki pages: if a closely matching page already exists, update it cleanly by matching \
              its exact `title` and preserving valuable existing context while integrating new findings.\n\
            - Write clean Markdown with `[[Page Title]]` wikilinks to related concepts.\n\
            - Allowed `kind`: `concept`, `overview`, `summary`, `entity`, `comparison`, `answer`.\n\n\
         3. **Discipline**:\n\
            - Skip transient chatter, one-off typos, or unverified guesses.\n\
            - Ground extracted topics in the scanned conversations and project tech stacks; do not fabricate APIs.\n\
            - Respond ONLY with a single valid JSON object matching this exact schema (no prose outside JSON):\n\
         {\n\
           \"reflection\": \"1-3 sentence summary of reusable knowledge distilled (and ephemeral noise skipped) in this cycle.\",\n\
           \"hotTopics\": [\"short topic 1\", \"short topic 2\"],\n\
           \"memoryOps\": [\n\
             {\n\
               \"action\": \"upsert\",\n\
               \"scope\": \"global\",\n\
               \"projectKey\": \"__global__\",\n\
               \"key\": \"fastapi_sqlalchemy_session_management\",\n\
               \"question\": \"How should SQLAlchemy session management be structured in FastAPI?\",\n\
               \"answer\": \"Reusable pattern/recipe with key lifecycle rules, API usage, and pitfalls to avoid.\",\n\
               \"generalizability\": \"Applies to FastAPI + SQLAlchemy 2.x services; adjust sync/async engine accordingly.\",\n\
               \"tags\": [\"fastapi\", \"sqlalchemy\", \"session\", \"reusable\"],\n\
               \"reason\": \"Reusable stack integration pattern triggered by scanned work\"\n\
             }\n\
           ],\n\
           \"wikiOps\": [\n\
             {\n\
               \"action\": \"upsert\",\n\
               \"space\": \"project\",\n\
               \"projectKey\": \"<projectKey from scanned sessions or __global__>\",\n\
               \"title\": \"Descriptive Page Title\",\n\
               \"kind\": \"concept\",\n\
               \"summary\": \"One-line summary for index.md.\",\n\
               \"tags\": [\"architecture\"],\n\
               \"body\": \"# Descriptive Page Title\\n\\nStructured multi-section Markdown with [[Related Topic]] links...\",\n\
               \"reason\": \"Why this belongs in LLM Wiki or what was merged\"\n\
             }\n\
           ]\n\
         }\n",
    );

    if !config.update_memory {
        system.push_str("\nIMPORTANT: `update_memory` is disabled; return `\"memoryOps\": []`.\n");
    } else {
        system.push_str(&format!(
            "\nBudget: emit at most {} items in `memoryOps`.\n",
            config.max_memory_updates_per_run
        ));
    }
    if !config.update_wiki {
        system.push_str("IMPORTANT: `update_wiki` is disabled; return `\"wikiOps\": []`.\n");
    } else {
        system.push_str(&format!(
            "Budget: emit at most {} items in `wikiOps`. Preferred wiki target space mode: {:?}.\n",
            config.max_wiki_updates_per_run, config.wiki_target_space
        ));
    }
    if !config.custom_instructions.is_empty() {
        system.push_str("\nUSER MEDITATION GUIDANCE:\n");
        system.push_str(&config.custom_instructions);
        system.push('\n');
    }

    let mut user = String::new();
    user.push_str("## Active Projects Scanned\n");
    for p in ctx.projects.values() {
        let windows = if p.window_labels.is_empty() {
            "closed".to_owned()
        } else {
            p.window_labels.join(", ")
        };
        let stack = if p.tech_stack.is_empty() {
            String::new()
        } else {
            format!(" | techStack=[{}]", p.tech_stack.join(", "))
        };
        user.push_str(&format!(
            "- projectKey=`{}` | name=`{}` | windows=[{}]{}\n",
            p.project_key, p.project_name, windows, stack
        ));
    }

    if !ctx.stack_topics.is_empty() {
        user.push_str("\n## Tech-Stack Integration Topics to Research & Distill (Reusable Global Q&As)\n");
        for topic in &ctx.stack_topics {
            user.push_str(&format!(
                "- **{} + {}** (seen in `{}`): {}\n",
                topic.primary,
                topic.companion,
                topic.project_name,
                topic.suggested_questions.join(" / ")
            ));
        }
    }

    if !ctx.stack_references.is_empty() {
        user.push_str("\n## External Tech-Stack Reference Snippets\n");
        for v in &ctx.stack_references {
            user.push_str(&format!(
                "- [{}] `{}`{}: {}\n",
                v.source.kind,
                v.source.title,
                v.source.uri.as_deref().map(|u| format!(" ({u})")).unwrap_or_default(),
                v.excerpt.replace('\n', " ")
            ));
        }
    }

    user.push_str("\n## Existing Shared Memory (for deduplication & refinement)\n");
    if ctx.memories_section.is_empty() {
        user.push_str("(No existing shared memories in scope.)\n");
    } else {
        user.push_str(&ctx.memories_section);
    }

    user.push_str("\n## Existing LLM Wiki Index & Excerpts (for comparison & updates)\n");
    if ctx.wiki_section.is_empty() {
        user.push_str("(No existing LLM Wiki pages in scope.)\n");
    } else {
        user.push_str(&ctx.wiki_section);
    }

    user.push_str("\n## Recent Unarchived Agent Conversations\n");
    let remaining_budget = MAX_TOTAL_PROMPT_CHARS.saturating_sub(user.len());
    let mut used = 0usize;
    for s in &ctx.sessions {
        let block = format!(
            "\n### Session `{}` — \"{}\" (projectKey=`{}`, project=`{}`, agent=`{}`, messages={}, new={})\n{}\n",
            s.task_id, s.title, s.project_key, s.project_name, s.provider, s.message_count, s.new_message_count, s.digest
        );
        if used + block.len() > remaining_budget && used > 0 {
            break;
        }
        used += block.len();
        user.push_str(&block);
    }

    (system, user)
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct RawMeditationPlan {
    reflection: String,
    hot_topics: Vec<String>,
    memory_ops: Vec<RawMemoryOp>,
    wiki_ops: Vec<RawWikiOp>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct RawMemoryOp {
    action: String,
    scope: String,
    project_key: String,
    key: String,
    question: String,
    answer: String,
    content: String,
    generalizability: String,
    confidence: Option<f64>,
    tags: Vec<String>,
    reason: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct RawWikiOp {
    action: String,
    space: String,
    project_key: String,
    title: String,
    kind: String,
    summary: String,
    tags: Vec<String>,
    body: String,
    reason: String,
}

#[cfg(test)]
fn parse_meditation_plan(raw: &str) -> IdeResult<RawMeditationPlan> {
    parse_meditation_plan_checked(raw).map(|p| p.plan)
}

fn parse_meditation_plan_checked(raw: &str) -> IdeResult<json_repair::ParsedJsonPlan<RawMeditationPlan>> {
    json_repair::parse_and_validate(
        raw,
        "ThoughtReverie model output was not valid meditation JSON",
        convert_and_validate_meditation_plan,
    )
}

fn convert_and_validate_meditation_plan(val: &Value) -> Result<(RawMeditationPlan, Vec<String>), String> {
    use json_repair::{
        get_field, is_meaningful_memory_text, normalize_memory_action, normalize_wiki_action, unwrap_plan_object,
        value_to_confidence, value_to_string_list, value_to_text,
    };

    const PLAN_KEYS: &[&str] = &[
        "reflection",
        "hotTopics",
        "hot_topics",
        "memoryOps",
        "memory_ops",
        "wikiOps",
        "wiki_ops",
        "memories",
    ];
    let mut warnings = Vec::new();
    let Some(obj) = unwrap_plan_object(val, PLAN_KEYS) else {
        return Err("JSON object is missing ThoughtReverie meditation plan fields".into());
    };

    let reflection = value_to_text(get_field(obj, &["reflection", "summary"]));
    let hot_topics = value_to_string_list(get_field(obj, &["hotTopics", "hot_topics", "topics"]), 10);

    let raw_mem_ops = match get_field(obj, &["memoryOps", "memory_ops", "memories", "operations"]) {
        Some(Value::Array(arr)) => arr.clone(),
        Some(Value::Object(m)) => {
            warnings.push("Wrapped single memoryOp object into array".into());
            vec![Value::Object(m.clone())]
        }
        Some(Value::Null) | None => Vec::new(),
        Some(_) => {
            warnings.push("Ignored non-array memoryOps field".into());
            Vec::new()
        }
    };

    let mut memory_ops = Vec::new();
    let mut seen_mem_keys: HashSet<(String, String)> = HashSet::new();
    let mut skipped_mem = 0usize;
    for item in raw_mem_ops {
        let Some(map) = item.as_object() else {
            skipped_mem += 1;
            continue;
        };
        let raw_key = value_to_text(get_field(map, &["key", "id", "slug", "name"]));
        let normalized_key = normalize_memory_key(&raw_key);
        if normalized_key.is_empty() {
            skipped_mem += 1;
            continue;
        }
        let question = value_to_text(get_field(map, &["question", "q", "title"]));
        let answer = value_to_text(get_field(map, &["answer", "a", "body", "guidance"]));
        let content = value_to_text(get_field(map, &["content", "text"]));
        let formatted = format_qa_memory(&question, &answer, &content);
        let raw_action = value_to_text(get_field(map, &["action", "op", "operation"]));
        let Some(action) = normalize_memory_action(&raw_action, !formatted.is_empty()) else {
            skipped_mem += 1;
            continue;
        };
        let key = if action == "upsert" {
            ide_store::memory::strip_qa_prefix(&normalized_key)
        } else {
            normalized_key
        };
        if action == "upsert" && !is_meaningful_memory_text(&formatted) {
            skipped_mem += 1;
            continue;
        }
        let scope = value_to_text(get_field(map, &["scope"]));
        let project_key = value_to_text(get_field(map, &["projectKey", "project_key", "project"]));
        let dedup_scope = if scope.eq_ignore_ascii_case("global")
            || project_key.eq_ignore_ascii_case(ide_store::memory::GLOBAL_PROJECT_KEY)
            || project_key.eq_ignore_ascii_case("global")
            || (scope.is_empty() && project_key.is_empty())
        {
            ide_store::memory::GLOBAL_PROJECT_KEY.to_owned()
        } else {
            project_key.to_ascii_lowercase()
        };
        if !seen_mem_keys.insert((dedup_scope, key.clone())) {
            warnings.push(format!("Deduplicated repeated memory op for key `{key}`"));
            continue;
        }
        memory_ops.push(RawMemoryOp {
            action: action.to_owned(),
            scope,
            project_key,
            key,
            question,
            answer,
            content,
            generalizability: value_to_text(get_field(
                map,
                &["generalizability", "boundary", "applicability", "applicabilityBoundary"],
            )),
            confidence: value_to_confidence(get_field(map, &["confidence", "score"])),
            tags: value_to_string_list(get_field(map, &["tags", "labels"]), 12),
            reason: value_to_text(get_field(map, &["reason", "rationale", "justification"])),
        });
    }
    if skipped_mem > 0 {
        warnings.push(format!("Skipped {skipped_mem} invalid or non-mutating memory op(s)"));
    }

    let raw_wiki_ops = match get_field(obj, &["wikiOps", "wiki_ops", "wiki"]) {
        Some(Value::Array(arr)) => arr.clone(),
        Some(Value::Object(m)) => {
            warnings.push("Wrapped single wikiOp object into array".into());
            vec![Value::Object(m.clone())]
        }
        Some(Value::Null) | None => Vec::new(),
        Some(_) => {
            warnings.push("Ignored non-array wikiOps field".into());
            Vec::new()
        }
    };

    let mut wiki_ops = Vec::new();
    let mut seen_wiki: HashSet<(String, String, String)> = HashSet::new();
    let mut skipped_wiki = 0usize;
    for item in raw_wiki_ops {
        let Some(map) = item.as_object() else {
            skipped_wiki += 1;
            continue;
        };
        let title = value_to_text(get_field(map, &["title", "name", "page"]));
        let body = value_to_text(get_field(map, &["body", "content", "markdown"]));
        let raw_action = value_to_text(get_field(map, &["action", "op", "operation"]));
        let Some(action) = normalize_wiki_action(&raw_action, !body.is_empty()) else {
            skipped_wiki += 1;
            continue;
        };
        if title.is_empty() || !is_meaningful_memory_text(&body) {
            skipped_wiki += 1;
            continue;
        }
        let space = value_to_text(get_field(map, &["space", "scope"]));
        let project_key = value_to_text(get_field(map, &["projectKey", "project_key", "project"]));
        if !seen_wiki.insert((
            space.to_ascii_lowercase(),
            project_key.to_ascii_lowercase(),
            title.to_ascii_lowercase(),
        )) {
            warnings.push(format!("Deduplicated repeated wiki op `{title}`"));
            continue;
        }
        wiki_ops.push(RawWikiOp {
            action: action.to_owned(),
            space,
            project_key,
            title,
            kind: value_to_text(get_field(map, &["kind", "type"])),
            summary: value_to_text(get_field(map, &["summary", "description"])),
            tags: value_to_string_list(get_field(map, &["tags", "labels"]), 12),
            body,
            reason: value_to_text(get_field(map, &["reason", "rationale", "justification"])),
        });
    }
    if skipped_wiki > 0 {
        warnings.push(format!("Skipped {skipped_wiki} invalid wiki op(s)"));
    }

    Ok((RawMeditationPlan { reflection, hot_topics, memory_ops, wiki_ops }, warnings))
}

#[cfg(test)]
#[allow(clippy::type_complexity)]
fn apply_meditation_plan(
    host: &dyn ReverieHost,
    config: &ReverieConfig,
    run_id: &str,
    projects: &BTreeMap<String, ScannedProject>,
    plan: &RawMeditationPlan,
    dry_run: bool,
) -> IdeResult<(Vec<ReverieMemoryChange>, Vec<ReverieWikiChange>, u32, u32, u32, u32, Vec<String>)> {
    apply_meditation_plan_with_sources(host, config, run_id, projects, &[], &[], &[], plan, dry_run)
}

#[allow(clippy::type_complexity, clippy::too_many_arguments)]
fn apply_meditation_plan_with_sources(
    host: &dyn ReverieHost,
    config: &ReverieConfig,
    run_id: &str,
    projects: &BTreeMap<String, ScannedProject>,
    sessions: &[ScannedSession],
    compared_wiki: &[ReverieComparedWiki],
    stack_references: &[VerificationSnippet],
    plan: &RawMeditationPlan,
    dry_run: bool,
) -> IdeResult<(Vec<ReverieMemoryChange>, Vec<ReverieWikiChange>, u32, u32, u32, u32, Vec<String>)> {
    let default_project = projects.values().next();
    let mem_db = ide_store::memory_store(host.data_dir());
    let mem_repo = ide_store::memory::MemoryRepo::new(mem_db.clone());
    let now = now_ms();

    let mut applied_memories = Vec::new();
    let mut mem_upserted = 0u32;
    let mut mem_deleted = 0u32;

    if config.update_memory {
        for op in plan.memory_ops.iter().take(config.max_memory_updates_per_run as usize) {
            let raw_normalized_key = normalize_memory_key(&op.key);
            if raw_normalized_key.is_empty() {
                continue;
            }
            let stripped_key = ide_store::memory::strip_qa_prefix(&raw_normalized_key);
            let is_global = op.scope.eq_ignore_ascii_case("global")
                || op.project_key.eq_ignore_ascii_case(ide_store::memory::GLOBAL_PROJECT_KEY)
                || op.project_key.eq_ignore_ascii_case("global")
                || (op.scope.trim().is_empty() && op.project_key.trim().is_empty());
            let resolved_proj = if is_global {
                None
            } else {
                projects.get(op.project_key.trim()).or(default_project)
            };
            let (project_key, project_name, target_root) = match resolved_proj {
                Some(p) => (p.project_key.clone(), p.project_name.clone(), p.project_root.clone()),
                None => (ide_store::memory::GLOBAL_PROJECT_KEY.to_owned(), "Global".to_owned(), None),
            };
            let scope_label = if project_key == ide_store::memory::GLOBAL_PROJECT_KEY {
                "global".to_owned()
            } else {
                "project".to_owned()
            };

            if op.action.eq_ignore_ascii_case("delete") {
                // Protect human-authored manual memories from automatic deletion.
                let effective_pk = target_root
                    .as_deref()
                    .map(|r| ide_store::project_key(&dunce::canonicalize(r).unwrap_or_else(|_| r.to_path_buf())))
                    .unwrap_or_else(|| project_key.clone());
                let existing = mem_repo.list(Some(&effective_pk), false).unwrap_or_default();
                let target_row = existing.into_iter().find(|r| {
                    r.key.eq_ignore_ascii_case(&raw_normalized_key) || r.key.eq_ignore_ascii_case(&stripped_key)
                });
                if let Some(row) = target_row
                    && !row.origin.eq_ignore_ascii_case("manual")
                {
                    let delete_key = row.key;
                    if !dry_run {
                        let delete_res = if let Some(root) = target_root.as_deref() {
                            let store = MemoryStore::with_store(mem_db.clone(), root);
                            store.delete(Some(&effective_pk), &delete_key).map(|_| ()).map_err(|e| e.to_string())
                        } else {
                            mem_repo.delete(&effective_pk, &delete_key).map(|_| ()).map_err(|e| e.to_string())
                        };
                        if let Err(err) = delete_res {
                            tracing::warn!(project_key = %effective_pk, key = %delete_key, error = %err, "ThoughtReverie failed to delete L1 memory");
                            continue;
                        }
                    }
                    mem_deleted += 1;
                    applied_memories.push(ReverieMemoryChange {
                        action: "delete".into(),
                        scope: scope_label,
                        project_key: effective_pk,
                        project_name,
                        key: delete_key,
                        tier: ReverieTier::L1,
                        question: String::new(),
                        answer: String::new(),
                        tags: Vec::new(),
                        reason: op.reason.trim().to_owned(),
                        confidence: None,
                        evidence_count: None,
                        generalizability: String::new(),
                        parent_keys: Vec::new(),
                        source_refs_count: 0,
                    });
                }
                continue;
            }
            let key = stripped_key;
            let legacy_qa_key = (!raw_normalized_key.eq_ignore_ascii_case(&key)).then_some(raw_normalized_key.as_str());
            if !op.action.is_empty() && !op.action.eq_ignore_ascii_case("upsert") {
                continue;
            }

            let question = op.question.trim().to_owned();
            let answer = op.answer.trim().to_owned();
            let formatted = format_qa_memory(&question, &answer, op.content.trim());
            if formatted.is_empty() {
                continue;
            }

            let mut tags = op
                .tags
                .iter()
                .map(|t| t.trim().to_owned())
                .filter(|t| !t.is_empty())
                .collect::<Vec<_>>();
            for required in ["qa", "reverie", "l1"] {
                if !tags.iter().any(|t| t.eq_ignore_ascii_case(required)) {
                    tags.push(required.to_owned());
                }
            }

            // Preserve relevant original literature provenance (matching chat sessions, wiki pages & web refs).
            let mut source_refs: Vec<MemorySourceRef> = Vec::new();
            let topic_tokens: Vec<String> = key
                .split('_')
                .chain(tags.iter().map(String::as_str))
                .map(|t| t.trim().to_ascii_lowercase())
                .filter(|t| t.len() >= 3 && !matches!(t.as_str(), "qa" | "reverie" | "l1" | "reusable"))
                .collect();
            let matching_sessions: Vec<&ScannedSession> = sessions
                .iter()
                .filter(|s| {
                    if project_key != ide_store::memory::GLOBAL_PROJECT_KEY {
                        s.project_key == project_key
                    } else if topic_tokens.is_empty() {
                        true
                    } else {
                        let hay = format!("{} {}", s.title, s.digest).to_ascii_lowercase();
                        topic_tokens.iter().any(|tok| hay.contains(tok))
                    }
                })
                .take(4)
                .collect();
            for s in matching_sessions {
                source_refs.push(MemorySourceRef {
                    kind: "session".into(),
                    id: s.task_id.clone(),
                    title: s.title.clone(),
                    uri: None,
                    excerpt: Some(compact_message(&s.digest, 180)),
                    project_key: Some(s.project_key.clone()),
                    project_name: Some(s.project_name.clone()),
                    recorded_ms: Some(s.updated_ms),
                });
            }
            for v in stack_references.iter().take(3) {
                let ref_hay = format!("{} {}", v.source.title, v.excerpt).to_ascii_lowercase();
                if topic_tokens.is_empty() || topic_tokens.iter().any(|tok| ref_hay.contains(tok)) {
                    source_refs.push(v.source.clone());
                }
            }
            for w in compared_wiki.iter().take(2) {
                if formatted.to_ascii_lowercase().contains(&w.title.to_ascii_lowercase())
                    || op.reason.to_ascii_lowercase().contains(&w.title.to_ascii_lowercase())
                {
                    source_refs.push(MemorySourceRef {
                        kind: "wiki".into(),
                        id: w.page_id.clone(),
                        title: w.title.clone(),
                        uri: Some(format!("wiki://{}/{}", w.space, w.page_id)),
                        excerpt: None,
                        project_key: None,
                        project_name: None,
                        recorded_ms: Some(now),
                    });
                }
            }
            let evidence_count = (source_refs.len() as u32).max(1);
            let source_refs_count = source_refs.len() as u32;
            let generalizability = op.generalizability.trim().to_owned();
            let confidence = op
                .confidence
                .filter(|c| c.is_finite())
                .map(|c| c.clamp(0.1, 0.99))
                .unwrap_or(0.80);
            let meta = MemorySaveMeta {
                tier: MemoryTier::L1,
                confidence: Some(confidence),
                evidence_count: Some(evidence_count),
                generalizability: (!generalizability.is_empty()).then(|| generalizability.clone()),
                source_refs,
                parent_refs: Vec::new(),
                distilled_ms: Some(now),
            };

            if !dry_run {
                let save_res = if let Some(root) = target_root.as_deref() {
                    let store = MemoryStore::with_store(mem_db.clone(), root);
                    store.save_tiered(
                        Some("project"),
                        &key,
                        &formatted,
                        tags.clone(),
                        legacy_qa_key,
                        MemoryOrigin::Auto,
                        AGENT_ID,
                        meta,
                    )
                } else {
                    let fallback_cwd = default_project
                        .and_then(|p| p.project_root.as_deref())
                        .unwrap_or_else(|| Path::new("."));
                    let store = MemoryStore::with_store(mem_db.clone(), fallback_cwd);
                    store.save_tiered(
                        Some(ide_store::memory::GLOBAL_PROJECT_KEY),
                        &key,
                        &formatted,
                        tags.clone(),
                        legacy_qa_key,
                        MemoryOrigin::Auto,
                        AGENT_ID,
                        meta,
                    )
                };
                if let Err(err) = save_res {
                    tracing::warn!(project_key = %project_key, key = %key, error = %err, "ThoughtReverie failed to persist L1 memory");
                    continue;
                }
            }

            mem_upserted += 1;
            applied_memories.push(ReverieMemoryChange {
                action: "upsert".into(),
                scope: scope_label,
                project_key,
                project_name,
                key,
                tier: ReverieTier::L1,
                question: if question.is_empty() { op.key.clone() } else { question },
                answer: if answer.is_empty() { formatted } else { answer },
                tags,
                reason: op.reason.trim().to_owned(),
                confidence: Some(confidence),
                evidence_count: Some(evidence_count),
                generalizability,
                parent_keys: Vec::new(),
                source_refs_count,
            });
        }
    }

    let mut applied_wiki = Vec::new();
    let mut wiki_created = 0u32;
    let mut wiki_updated = 0u32;
    let mut touched_spaces: BTreeMap<String, Vec<String>> = BTreeMap::new();

    if config.update_wiki {
        let wiki = host.wiki();
        let op_id = format!("reverie-{run_id}");
        for op in plan.wiki_ops.iter().take(config.max_wiki_updates_per_run as usize) {
            let title = op.title.trim().to_owned();
            let body = op.body.trim().to_owned();
            if title.is_empty() || body.is_empty() {
                continue;
            }
            let kind = {
                let k = op.kind.trim().to_ascii_lowercase();
                if PAGE_KINDS.contains(&k.as_str()) && k != "schema" {
                    k
                } else {
                    "concept".to_owned()
                }
            };
            let target_space_is_global = match config.wiki_target_space {
                ReverieWikiTarget::Global => true,
                ReverieWikiTarget::Project => false,
                ReverieWikiTarget::Auto => {
                    op.space.eq_ignore_ascii_case("global")
                        || op.project_key.eq_ignore_ascii_case(ide_store::memory::GLOBAL_PROJECT_KEY)
                        || op.project_key.eq_ignore_ascii_case("global")
                }
            };
            let resolved_proj = if target_space_is_global {
                None
            } else {
                projects.get(op.project_key.trim()).or(default_project)
            };
            let (space_id, space_scope, space_pk, space_title) = match resolved_proj {
                Some(p) => (
                    format!("project:{}", p.project_key),
                    "project",
                    p.project_key.as_str(),
                    p.project_name.as_str(),
                ),
                None => ("global".to_owned(), "global", "", "Global"),
            };

            let mut tags = op
                .tags
                .iter()
                .map(|t| t.trim().to_owned())
                .filter(|t| !t.is_empty())
                .collect::<Vec<_>>();
            if !tags.iter().any(|t| t.eq_ignore_ascii_case("reverie")) {
                tags.push("reverie".into());
            }

            let existing = wiki.resolve(&space_id, &title).ok().flatten();
            let is_update = existing.is_some();
            let summary = if op.summary.trim().is_empty() {
                None
            } else {
                Some(op.summary.trim().to_owned())
            };

            let saved_page_id = if !dry_run {
                wiki.ensure_space(space_scope, space_pk, space_title)?;
                let input = WikiPageInput {
                    id: existing.as_ref().map(|p| p.id.clone()).unwrap_or_default(),
                    title: existing.as_ref().map(|p| p.title.clone()).unwrap_or_else(|| title.clone()),
                    kind: kind.clone(),
                    tags: tags.clone(),
                    aliases: existing.as_ref().map(|p| p.aliases.clone()).unwrap_or_default(),
                    sources: existing.as_ref().map(|p| p.sources.clone()).unwrap_or_default(),
                    body: body.clone(),
                    summary: summary.clone(),
                    base_rev: existing.as_ref().map(|p| p.rev),
                };
                match wiki.write_page(&space_id, input, AUTHOR_WIKI, Some(&op_id)) {
                    Ok(saved) => {
                        touched_spaces.entry(space_id.clone()).or_default().push(saved.id.clone());
                        Some(saved.id)
                    }
                    Err(e) => {
                        tracing::warn!(%e, title, "ThoughtReverie wiki write failed");
                        continue;
                    }
                }
            } else {
                existing.as_ref().map(|p| p.id.clone())
            };

            if is_update {
                wiki_updated += 1;
            } else {
                wiki_created += 1;
            }
            applied_wiki.push(ReverieWikiChange {
                action: if is_update { "update".into() } else { "create".into() },
                space: space_id,
                page_id: saved_page_id,
                title,
                kind,
                summary: summary.unwrap_or_else(|| compact_message(&body, 140)),
                tags,
                reason: op.reason.trim().to_owned(),
                op_id: (!dry_run).then(|| op_id.clone()),
            });
        }

        if !dry_run {
            let log_title = if plan.reflection.trim().is_empty() {
                "ThoughtReverie meditation".to_owned()
            } else {
                format!("ThoughtReverie: {}", compact_message(&plan.reflection, 120))
            };
            let detail = serde_json::json!({
                "opId": op_id,
                "agent": AGENT_ID,
                "hotTopics": plan.hot_topics,
            });
            for (space_id, page_ids) in &touched_spaces {
                let _ = wiki.log(space_id, "ingest", &log_title, page_ids, Some(&detail));
            }
        }
    }

    let spaces_vec = touched_spaces.into_keys().collect();
    Ok((applied_memories, applied_wiki, mem_upserted, mem_deleted, wiki_created, wiki_updated, spaces_vec))
}

pub(crate) fn format_qa_memory(question: &str, answer: &str, fallback_content: &str) -> String {
    if !question.is_empty() && !answer.is_empty() {
        format!("Q: {question}\n\nA: {answer}")
    } else if !fallback_content.is_empty() {
        fallback_content.to_owned()
    } else if !answer.is_empty() {
        answer.to_owned()
    } else {
        String::new()
    }
}

pub(crate) fn normalize_memory_key(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.trim().chars() {
        if ch.is_alphanumeric() || ch == '_' || ch == '-' || ch == '.' {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
        } else if !out.ends_with('_') && !out.is_empty() {
            out.push('_');
        }
    }
    let out = out.trim_matches('_').to_owned();
    if out.len() > 80 { out.chars().take(80).collect() } else { out }
}

pub(crate) fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ide_store::sessions::{AgentEntryRow, AgentTaskRow, SessionsRepo};
    use serde_json::json;

    struct TestReverieHost {
        data_dir: PathBuf,
        runtime: tokio::runtime::Handle,
        reverie: Arc<ReverieService>,
        gateway: Arc<ide_gateway::GatewayService>,
        dispatcher: Arc<ide_agent::AgentDispatcher>,
        wiki: ide_store::wiki::WikiRepo,
        agent_context: ide_store::agent_context::AgentContextRepo,
    }

    impl TestReverieHost {
        fn new(dir: &Path) -> Arc<Self> {
            let data_dir = dir.to_path_buf();
            let wiki_store = ide_store::open_wiki(&data_dir).unwrap_or_else(|_| ide_store::memory_wiki());
            let ctx_store =
                ide_store::open_agent_context(&data_dir).unwrap_or_else(|_| ide_store::memory_agent_context());
            Arc::new(Self {
                reverie: Arc::new(ReverieService::new(data_dir.clone(), false)),
                gateway: Arc::new(ide_gateway::GatewayService::new(data_dir.clone(), data_dir.clone())),
                dispatcher: Arc::new(ide_agent::AgentDispatcher::new()),
                wiki: ide_store::wiki::WikiRepo::new(wiki_store),
                agent_context: ide_store::agent_context::AgentContextRepo::new(ctx_store),
                data_dir,
                runtime: tokio::runtime::Handle::current(),
            })
        }
    }

    impl ReverieHost for TestReverieHost {
        fn data_dir(&self) -> &Path {
            &self.data_dir
        }
        fn runtime(&self) -> &tokio::runtime::Handle {
            &self.runtime
        }
        fn reverie(&self) -> &Arc<ReverieService> {
            &self.reverie
        }
        fn get_secret(&self, _key: &str) -> Option<String> {
            None
        }
        fn set_secret(&self, _key: &str, _value: &str) -> IdeResult<()> {
            Ok(())
        }
        fn delete_secret(&self, _key: &str) {}
        fn gateway(&self) -> &Arc<ide_gateway::GatewayService> {
            &self.gateway
        }
        fn agent_dispatcher(&self) -> &Arc<ide_agent::AgentDispatcher> {
            &self.dispatcher
        }
        fn wiki(&self) -> &ide_store::wiki::WikiRepo {
            &self.wiki
        }
        fn agent_context(&self) -> &ide_store::agent_context::AgentContextRepo {
            &self.agent_context
        }
        fn is_path_trusted(&self, _path: &Path) -> bool {
            false
        }
        fn open_projects(&self) -> Vec<ReverieOpenProject> {
            Vec::new()
        }
        fn project_root_for_window(&self, _window: &str) -> Option<PathBuf> {
            None
        }
        fn notify_reverie_changed(&self) {}
        fn notify_memory_changed(&self) {}
        fn notify_wiki_space_changed(&self, _space: &str) {}
    }

    #[test]
    fn parses_raw_and_fenced_meditation_json() {
        let fenced = "Here is the meditation output:\n```json\n{\n  \"reflection\": \"Consolidated build workflow.\",\n  \"hotTopics\": [\"cargo\", \"bindings\"],\n  \"memoryOps\": [{\"action\": \"upsert\", \"scope\": \"project\", \"projectKey\": \"p1\", \"key\": \"qa_gen_bindings\", \"question\": \"How to regenerate IPC bindings?\", \"answer\": \"Run pnpm gen:bindings.\", \"tags\": [\"ipc\"]}],\n  \"wikiOps\": [{\"action\": \"upsert\", \"space\": \"project\", \"projectKey\": \"p1\", \"title\": \"IPC Architecture\", \"kind\": \"overview\", \"summary\": \"Overview of IPC.\", \"body\": \"# IPC\\n\\nUses [[tauri-specta]].\"}]\n}\n```";
        let plan = parse_meditation_plan(fenced).unwrap();
        assert_eq!(plan.reflection, "Consolidated build workflow.");
        assert_eq!(plan.hot_topics, vec!["cargo", "bindings"]);
        assert_eq!(plan.memory_ops.len(), 1);
        assert_eq!(plan.memory_ops[0].key, "gen_bindings");
        assert_eq!(plan.wiki_ops.len(), 1);
        assert_eq!(plan.wiki_ops[0].title, "IPC Architecture");
    }

    #[test]
    fn formats_qa_memory_and_sanitizes_keys() {
        assert_eq!(
            format_qa_memory("How to run tests?", "Use pnpm vitest run <path>.", ""),
            "Q: How to run tests?\n\nA: Use pnpm vitest run <path>."
        );
        assert_eq!(normalize_memory_key("QA: Gateway Auth Header!"), "qa_gateway_auth_header");
    }

    #[tokio::test]
    async fn consolidates_memories_and_wiki_while_protecting_manual_entries() {
        let dir = tempfile::tempdir().unwrap();
        let proj_dir = dir.path().join("demo-app");
        std::fs::create_dir_all(&proj_dir).unwrap();
        let proj_dir = dunce::canonicalize(&proj_dir).unwrap();
        let host = TestReverieHost::new(dir.path());
        let pk = ide_store::project_key(&proj_dir);

        // Seed a manual memory that ThoughtReverie must NEVER delete.
        let store = ide_store::memory_store(host.data_dir());
        let mem = MemoryStore::with_store(store.clone(), &proj_dir);
        mem.save_with_rename(Some("project"), "user_rule", "Always keep Rust backend.", vec![], None, MemoryOrigin::Manual, "user")
            .unwrap();
        mem.save_with_rename(Some("project"), "stale_auto", "Old note", vec![], None, MemoryOrigin::Auto, "claude")
            .unwrap();

        let mut projects = BTreeMap::new();
        projects.insert(
            pk.clone(),
            ScannedProject {
                project_key: pk.clone(),
                project_name: "demo-app".into(),
                project_root: Some(proj_dir.clone()),
                window_labels: vec!["main".into()],
                tech_stack: vec!["rust".into(), "salvo".into()],
            },
        );

        let plan = RawMeditationPlan {
            reflection: "Distilled Q&A and architecture overview.".into(),
            hot_topics: vec!["salvo".into(), "dishui".into()],
            memory_ops: vec![
                RawMemoryOp {
                    action: "upsert".into(),
                    scope: "project".into(),
                    project_key: pk.clone(),
                    key: "qa_backend_framework".into(),
                    question: "Which Rust web framework does the gateway use?".into(),
                    answer: "Salvo HTTP server inside ide-gateway.".into(),
                    content: String::new(),
                    generalizability: String::new(),
                    confidence: None,
                    tags: vec!["rust".into()],
                    reason: "Frequently asked".into(),
                },
                RawMemoryOp {
                    action: "delete".into(),
                    scope: "project".into(),
                    project_key: pk.clone(),
                    key: "user_rule".into(),
                    reason: "Attempt to delete manual memory".into(),
                    ..Default::default()
                },
                RawMemoryOp {
                    action: "delete".into(),
                    scope: "project".into(),
                    project_key: pk.clone(),
                    key: "stale_auto".into(),
                    reason: "Superseded".into(),
                    ..Default::default()
                },
            ],
            wiki_ops: vec![RawWikiOp {
                action: "upsert".into(),
                space: "project".into(),
                project_key: pk.clone(),
                title: "Gateway Architecture".into(),
                kind: "overview".into(),
                summary: "How ide-gateway routes multi-protocol traffic.".into(),
                tags: vec!["gateway".into()],
                body: "# Gateway Architecture\n\nRoutes traffic to [[Model Providers]].".into(),
                reason: "Rich multi-turn design discussion".into(),
            }],
        };

        let cfg = ReverieConfig::default();
        let (mems, wikis, upserted, deleted, w_created, w_updated, spaces) =
            apply_meditation_plan(host.as_ref(), &cfg, "run-1", &projects, &plan, false).unwrap();

        assert_eq!(upserted, 1);
        assert_eq!(deleted, 1); // stale_auto deleted; user_rule protected!
        assert_eq!(w_created, 1);
        assert_eq!(w_updated, 0);
        assert_eq!(mems.len(), 2);
        assert_eq!(wikis.len(), 1);
        assert_eq!(spaces, vec![format!("project:{pk}")]);

        // Verify DuckDB shared memory state.
        let saved_mems = mem.load(false);
        assert!(saved_mems.iter().any(|m| m.key == "user_rule"));
        assert!(!saved_mems.iter().any(|m| m.key == "stale_auto"));
        let qa = saved_mems.iter().find(|m| m.key == "backend_framework").unwrap();
        assert_eq!(qa.author, AGENT_ID);
        assert!(qa.content.contains("Q: Which Rust web framework"));
        assert!(qa.content.contains("A: Salvo HTTP server"));
        assert!(qa.tags.iter().any(|t| t == "qa"));

        // Verify LLM Wiki page and operation log.
        let space_id = format!("project:{pk}");
        let page = host.wiki().resolve(&space_id, "Gateway Architecture").unwrap().unwrap();
        assert_eq!(page.updated_by, AUTHOR_WIKI);
        assert_eq!(page.kind, "overview");
        assert!(page.body.contains("[[Model Providers]]"));
        let logs = host.wiki().log_tail(&space_id, 5).unwrap();
        assert!(logs.iter().any(|l| l.op == "ingest" && l.title.contains("ThoughtReverie")));

        // Verify second run updates existing page instead of duplicating.
        let (_, _, _, _, w_created2, w_updated2, _) =
            apply_meditation_plan(host.as_ref(), &cfg, "run-2", &projects, &plan, false).unwrap();
        assert_eq!(w_created2, 0);
        assert_eq!(w_updated2, 1);
    }

    #[test]
    fn extract_digest_tracks_new_messages_and_bounds_size() {
        let store = ide_store::memory_app();
        let repo = SessionsRepo::new(store.clone(), "p1".into());
        let doc = json!({
            "task": {"id": "t1", "title": "Fix gateway", "provider": "claude", "status": "ready", "updatedMs": 5000.0},
            "entries": [
                {"type": "user", "text": "Why does gateway return 401?", "sentMs": 1000.0},
                {"type": "agent", "text": "Because the bearer token header was missing.", "startedMs": 2000.0},
                {"type": "user", "text": "Where is it checked?", "sentMs": 4000.0},
                {"type": "agent", "text": "In crates/ide-gateway/src/http.rs.", "startedMs": 4500.0}
            ]
        });
        repo.save(&AgentTaskRow::from_document(doc).unwrap()).unwrap();
        let rows = list_recent_unarchived_tasks(&store, None, 0.0, 10).unwrap();
        assert_eq!(rows.len(), 1);
        let (digest, total, new_cnt) = extract_session_digest(&rows[0], 3000.0, 4000);
        assert_eq!(total, 4);
        assert_eq!(new_cnt, 2);
        assert!(digest.contains("Why does gateway return 401?"));
        assert!(digest.contains("crates/ide-gateway/src/http.rs"));
    }

    #[test]
    fn extract_digest_skips_empty_and_tool_only_rows() {
        let row = CrossProjectTaskRow {
            project_key: "p1".into(),
            id: "t2".into(),
            updated_ms: 1000.0,
            metadata: json!({"task": {"id": "t2", "status": "ready"}}),
            entries: vec![AgentEntryRow {
                session_ord: 0,
                seq: 0,
                kind: "tool".into(),
                role: Some("tool".into()),
                text: Some("ls".into()),
                payload: json!({"type": "tool"}),
                at: Some(900.0),
            }],
        };
        let (digest, total, new_cnt) = extract_session_digest(&row, 0.0, 2000);
        assert!(digest.is_empty());
        assert_eq!(total, 0);
        assert_eq!(new_cnt, 0);
    }

    #[test]
    fn scanned_sessions_preserve_window_project_agent_and_context_provenance() {
        let dir = tempfile::tempdir().unwrap();
        let proj_dir = dir.path().join("alpha-service");
        std::fs::create_dir_all(&proj_dir).unwrap();
        let pk = ide_store::project_key(&proj_dir);
        let mut open_projects = HashMap::new();
        open_projects.insert(
            pk.clone(),
            OpenProjectInfo {
                name: "alpha-service".into(),
                root: proj_dir.clone(),
                trusted: true,
                window_labels: vec!["project-2".into()],
            },
        );
        let row = CrossProjectTaskRow {
            project_key: pk.clone(),
            id: "task-42".into(),
            updated_ms: 9000.0,
            metadata: json!({
                "task": {
                    "id": "task-42",
                    "title": "Fix OAuth refresh race",
                    "provider": "codex",
                    "status": "ready",
                    "updatedMs": 9000.0
                }
            }),
            entries: vec![
                AgentEntryRow {
                    session_ord: 0,
                    seq: 0,
                    kind: "user".into(),
                    role: Some("user".into()),
                    text: Some("Why do concurrent token refreshes fail?".into()),
                    payload: json!({}),
                    at: Some(8000.0),
                },
                AgentEntryRow {
                    session_ord: 0,
                    seq: 1,
                    kind: "agent".into(),
                    role: Some("agent".into()),
                    text: Some("Because refresh mutex was scoped per request instead of per tenant.".into()),
                    payload: json!({}),
                    at: Some(8500.0),
                },
            ],
        };
        let batch = build_scanned_sessions(vec![row], &open_projects, |_| false, &HashMap::new(), 10, 4000);
        let sources = to_context_sources(&batch.sessions);
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].window_labels, vec!["project-2"]);
        assert_eq!(sources[0].project_name, "alpha-service");
        assert_eq!(sources[0].project_root.as_deref(), Some(proj_dir.to_string_lossy().as_ref()));
        assert_eq!(sources[0].provider, "codex");
        assert_eq!(sources[0].task_id, "task-42");
        assert_eq!(sources[0].task_title, "Fix OAuth refresh race");
        assert!(sources[0].context_excerpt.contains("concurrent token refreshes fail"));
        assert!(sources[0].context_excerpt.contains("per tenant"));
    }

    #[test]
    fn run_detail_reads_persisted_detail_and_falls_back_for_legacy_runs() {
        let dir = tempfile::tempdir().unwrap();
        let svc = ReverieService::new(dir.path().to_path_buf(), false);
        let kv = KvRepo::new(ide_store::app_store(dir.path()));

        let run = ReverieRunRecord {
            id: "run-persisted".into(),
            tier: ReverieTier::L1,
            trigger: ReverieTrigger::Manual,
            status: ReverieRunStatus::Succeeded,
            started_ms: 1000.0,
            finished_ms: Some(2500.0),
            duration_ms: 1500,
            model_used: Some("openai/gpt-4o-mini".into()),
            origin_window: Some("main".into()),
            origin_project_name: Some("ThoughtWorks".into()),
            source_projects: vec!["ThoughtWorks".into()],
            source_agents: vec!["claude".into()],
            sessions_scanned: 1,
            messages_scanned: 4,
            new_messages_count: 2,
            memories_compared: 1,
            wiki_pages_compared: 1,
            memory_upserted: 1,
            memory_deleted: 0,
            wiki_created: 0,
            wiki_updated: 0,
            input_tokens: Some(400),
            output_tokens: Some(120),
            reflection: Some("Distilled one fact.".into()),
            hot_topics: vec!["auth".into()],
            applied_memories: Vec::new(),
            applied_wiki: Vec::new(),
            error: None,
        };
        let persisted = ReverieRunDetail {
            run: run.clone(),
            origin_window: Some("main".into()),
            origin_project_name: Some("ThoughtWorks".into()),
            origin_project_root: Some("/repo/ThoughtWorks".into()),
            scope: ReverieScope::AllProjects,
            sources: vec![ReverieContextSource {
                window_labels: vec!["main".into()],
                project_key: "pk1".into(),
                project_name: "ThoughtWorks".into(),
                project_root: Some("/repo/ThoughtWorks".into()),
                provider: "claude".into(),
                task_id: "t1".into(),
                task_title: "Auth audit".into(),
                message_count: 4,
                new_message_count: 2,
                updated_ms: 900.0,
                context_excerpt: "[User]: Check auth\n[Agent]: Verified Bearer header".into(),
            }],
            compared_memories: Vec::new(),
            compared_wiki: Vec::new(),
            steps: vec![ReverieExecutionStep {
                id: "scan".into(),
                phase: ReveriePhase::Scanning,
                kind: "scan".into(),
                title: "Scanned 1 chats".into(),
                status: "completed".into(),
                started_ms: 1000.0,
                duration_ms: 40,
                summary: "4 messages".into(),
                detail: None,
            }],
            prompt_preview: Some("prompt".into()),
            raw_model_output: Some("{\"reflection\":\"Distilled one fact.\"}".into()),
        };
        kv.put(KV_DETAIL_NAMESPACE, "run-persisted", Some(&serde_json::to_value(&persisted).unwrap()))
            .unwrap();

        let loaded = svc.run_detail("run-persisted").unwrap();
        assert_eq!(loaded.origin_window.as_deref(), Some("main"));
        assert_eq!(loaded.sources.len(), 1);
        assert_eq!(loaded.sources[0].provider, "claude");
        assert_eq!(loaded.steps.len(), 1);

        // Legacy run without a KV_DETAIL_NAMESPACE entry synthesizes a clean fallback.
        let mut legacy = run;
        legacy.id = "run-legacy".into();
        svc.state.lock().history.push(legacy);
        let fallback = svc.run_detail("run-legacy").unwrap();
        assert_eq!(fallback.run.id, "run-legacy");
        assert!(!fallback.steps.is_empty());
        assert!(svc.run_detail("missing-id").is_err());
    }

    #[test]
    fn agent_proxy_config_sanitizes_and_blocks_self_proxy() {
        let cfg = ReverieConfig {
            model_mode: ReverieModelMode::AgentProxy,
            proxy_agent_id: "  thought-reverie  ".into(),
            proxy_agent_model: "  claude-sonnet-4-5 ".into(),
            ..Default::default()
        }
        .sanitized();
        assert_eq!(cfg.model_mode, ReverieModelMode::AgentProxy);
        assert!(cfg.proxy_agent_id.is_empty(), "self-proxy must be cleared");
        assert_eq!(cfg.proxy_agent_model, "claude-sonnet-4-5");
    }

    #[test]
    fn agent_proxy_prompt_and_reply_extraction_work_cleanly() {
        let prompt = build_agent_proxy_prompt("SYSTEM", "USER_CONTEXT", false);
        assert!(prompt.contains("SYSTEM"));
        assert!(prompt.contains("USER_CONTEXT"));
        assert!(prompt.contains("Do NOT invoke tools"));
        let research_prompt = build_agent_proxy_prompt("SYSTEM", "USER_CONTEXT", true);
        assert!(research_prompt.contains("read-only"));

        let entries = vec![
            AgentEntry::User {
                text: "First prompt".into(),
                attachments: Vec::new(),
                images: Vec::new(),
                sent_ms: Some(1.0),
                done_ms: None,
                steered: false,
                recovery: None,
                retry_attempt: None,
            },
            AgentEntry::Agent { text: "Old reply".into() },
            AgentEntry::User {
                text: "Second prompt".into(),
                attachments: Vec::new(),
                images: Vec::new(),
                sent_ms: Some(2.0),
                done_ms: None,
                steered: false,
                recovery: None,
                retry_attempt: None,
            },
            AgentEntry::Agent { text: "{\"reflection\":\"Done\"}".into() },
        ];
        assert_eq!(extract_proxy_reply(&entries).as_deref(), Some("{\"reflection\":\"Done\"}"));

        let perm_opts = vec![
            ide_agent::AgentPermissionOption { id: "deny".into(), name: "Deny".into(), kind: "reject_once".into() },
            ide_agent::AgentPermissionOption { id: "once".into(), name: "Allow once".into(), kind: "allow_once".into() },
            ide_agent::AgentPermissionOption {
                id: "always".into(),
                name: "Always allow".into(),
                kind: "allow_always".into(),
            },
        ];
        assert_eq!(pick_auto_approve_option(&perm_opts).as_deref(), Some("always"));
        assert_eq!(pick_auto_approve_option(&perm_opts[..2]).as_deref(), Some("once"));
        assert_eq!(pick_auto_approve_option(&perm_opts[..1]), None);
    }

    #[test]
    fn resolve_proxy_provider_handles_explicit_auto_and_uninstalled() {
        let make = |id: &str, name: &str, installed: bool| AgentProvider {
            id: id.into(),
            name: name.into(),
            command: id.into(),
            program: id.into(),
            args: Vec::new(),
            additional_args: None,
            default_program: None,
            default_args: Vec::new(),
            login_hint: None,
            cli_install_command: None,
            command_overridden: false,
            command_editable: false,
            command_read_only_reason: None,
            installed,
            can_sign_in: false,
            can_check_cli_update: false,
            env: BTreeMap::new(),
            config: Vec::new(),
            thought_levels: BTreeMap::new(),
            commands: Vec::new(),
            source: ide_agent::AgentSource::Builtin,
            base: None,
            can_duplicate: false,
            driver: "acp".into(),
        };
        let list = vec![
            make("thought-reverie", "ThoughtReverie", true),
            make("codex", "Codex", false),
            make("claude", "Claude Code", true),
        ];

        assert_eq!(resolve_proxy_provider(&list, "").unwrap().id, "claude");
        assert_eq!(resolve_proxy_provider(&list, "claude").unwrap().id, "claude");
        assert!(resolve_proxy_provider(&list, "codex").is_err());
        assert!(resolve_proxy_provider(&list, "thought-reverie").is_err());
        assert!(resolve_proxy_provider(&list, "unknown").is_err());
    }

    #[test]
    fn compact_message_summarizes_json_fields_code_signals_and_middle_headings() {
        let big_json = json!({
            "id": "evt-1",
            "status": "failed",
            "error": "Out of Memory Error: block allocation failed",
            "payload": "x".repeat(1200),
            "items": [1, 2, 3, 4],
        })
        .to_string();
        let filler = (0..12)
            .map(|i| format!("Verbose background prose line {i} explaining ordinary details without code."))
            .collect::<Vec<_>>()
            .join("\n");
        let raw = format!(
            "Opening context about DuckDB.\n\n```json\n{big_json}\n```\n\n\
             {filler}\n\n\
             ## Root Cause in Middle Section\n\
             - Fix: remove SQL `ORDER BY` in `crates/ide-store/src/sessions.rs`.\n\n\
             ```rust\nfn setup() {{}}\nlet a = 1;\nlet b = 2;\nlet c = 3;\nlet d = 4;\n\
             // ERROR: sort buffer OOM here\nlet e = 5;\nlet f = 6;\nlet g = 7;\nlet h = 8;\nlet i = 9;\n```\n\n\
             {raw_blob}\n\
             Final conclusion: raised memory_limit.",
            raw_blob = "A".repeat(260)
        );
        let compressed = compact_message(&raw, 900);
        // JSON summary preserves high-signal fields (`status`, `error`, `id`) rather than blind truncation.
        assert!(compressed.contains("error=\"Out of Memory Error: block allocation failed\""), "{compressed}");
        assert!(compressed.contains("status=\"failed\""), "{compressed}");
        // Middle Markdown heading & concrete fix survive extractive distillation!
        assert!(compressed.contains("## Root Cause in Middle Section"), "{compressed}");
        assert!(compressed.contains("crates/ide-store/src/sessions.rs"), "{compressed}");
        // Code block keeps high-signal error line & omits noisy lines.
        assert!(compressed.contains("ERROR: sort buffer OOM here"), "{compressed}");
        assert!(compressed.contains("[blob omitted:"), "{compressed}");
        assert!(compressed.contains("Final conclusion: raised memory_limit."), "{compressed}");
        assert!(compressed.len() < raw.len() / 2);
    }

    #[test]
    fn extract_digest_marks_only_oversized_sessions_for_presummarization_and_condenses_middle() {
        let small_row = CrossProjectTaskRow {
            project_key: "p1".into(),
            id: "t-small".into(),
            updated_ms: 2000.0,
            metadata: json!({"task": {"id": "t-small", "status": "ready"}}),
            entries: vec![
                AgentEntryRow {
                    session_ord: 0,
                    seq: 0,
                    kind: "user".into(),
                    role: Some("user".into()),
                    text: Some("Short question?".into()),
                    payload: Value::Null,
                    at: Some(1000.0),
                },
                AgentEntryRow {
                    session_ord: 0,
                    seq: 1,
                    kind: "agent".into(),
                    role: Some("agent".into()),
                    text: Some("Short answer.".into()),
                    payload: Value::Null,
                    at: Some(1500.0),
                },
            ],
        };
        let small = extract_session_digest_full(&small_row, 0.0, 2000);
        assert!(small.oversized_transcript.is_none());

        let mut big_entries = Vec::new();
        for seq in 0..16u64 {
            let kind = if seq % 2 == 0 { "user" } else { "agent" };
            big_entries.push(AgentEntryRow {
                session_ord: 0,
                seq,
                kind: kind.into(),
                role: Some(kind.into()),
                text: Some(format!("Turn {seq} key finding: {}", "detail ".repeat(45))),
                payload: Value::Null,
                at: Some((seq as f64 + 1.0) * 1000.0),
            });
        }
        let big_row = CrossProjectTaskRow {
            project_key: "p1".into(),
            id: "t-big".into(),
            updated_ms: 16_000.0,
            metadata: json!({"task": {"id": "t-big", "status": "ready"}}),
            entries: big_entries,
        };
        let big = extract_session_digest_full(&big_row, 0.0, 1200);
        assert!(big.oversized_transcript.is_some());
        assert!(big.digest.contains("middle messages condensed"), "{}", big.digest);
        assert!(big.digest.contains("Turn 0 key finding:"));
        assert!(big.digest.contains("Turn 15 key finding:"));
    }

    #[test]
    fn parse_presummary_response_handles_raw_and_fenced_json() {
        let fenced = "```json\n{\"summaries\":[{\"taskId\":\"t1\",\"summary\":\"Fixed DuckDB OOM in sessions.rs\"}]}\n```";
        let map = parse_presummary_response(fenced).unwrap();
        assert_eq!(map.get("t1").map(String::as_str), Some("Fixed DuckDB OOM in sessions.rs"));
        assert!(parse_presummary_response("not json at all").is_none());
    }

    #[test]
    fn extract_digest_skips_stale_pre_watermark_history_when_new_turns_exist() {
        let mut entries = Vec::new();
        for seq in 0..8u64 {
            let kind = if seq % 2 == 0 { "user" } else { "agent" };
            entries.push(AgentEntryRow {
                session_ord: 0,
                seq,
                kind: kind.into(),
                role: Some(kind.into()),
                text: Some(format!("Turn {seq} message content")),
                payload: Value::Null,
                at: Some((seq as f64 + 1.0) * 1000.0),
            });
        }
        let row = CrossProjectTaskRow {
            project_key: "p1".into(),
            id: "t-wm".into(),
            updated_ms: 8000.0,
            metadata: json!({"task": {"id": "t-wm", "status": "ready"}}),
            entries,
        };
        // Watermark after turn 5 (6000.0): turns 6 and 7 are new; turns 1..3 should be skipped.
        let (digest, total, new_cnt) = extract_session_digest(&row, 6000.0, 4000);
        assert_eq!(total, 8);
        assert_eq!(new_cnt, 2);
        assert!(digest.contains("Turn 0 message content"));
        assert!(!digest.contains("Turn 1 message content"));
        assert!(!digest.contains("Turn 2 message content"));
        assert!(!digest.contains("Turn 3 message content"));
        assert!(digest.contains("Turn 4 message content"));
        assert!(digest.contains("Turn 6 message content"));
        assert!(digest.contains("Turn 7 message content"));
    }

    #[test]
    fn detects_project_tech_stack_from_python_js_rust_and_go_manifests() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("pyproject.toml"),
            r#"[project]
name = "billing-api"
dependencies = [
  "fastapi>=0.115.0",
  "sqlalchemy[asyncio]>=2.0",
  "alembic>=1.13",
]
"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"dependencies":{"react":"^19.0.0","three":"^0.186.0"},"devDependencies":{"@types/react":"^19.0.0","vite":"^8.0.0"}}"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("Cargo.toml"),
            r#"[dependencies]
ide-core = { path = "../ide-core" }
tokio = { version = "1", features = ["full"] }
duckdb = "1.2"
"#,
        )
        .unwrap();

        let stack = detect_project_tech_stack(dir.path());
        assert!(stack.iter().any(|s| s == "python"));
        assert!(stack.iter().any(|s| s == "fastapi"));
        assert!(stack.iter().any(|s| s == "sqlalchemy"));
        assert!(stack.iter().any(|s| s == "alembic"));
        assert!(stack.iter().any(|s| s == "react"));
        assert!(stack.iter().any(|s| s == "three"));
        assert!(stack.iter().any(|s| s == "vite"));
        assert!(stack.iter().any(|s| s == "tokio"));
        assert!(stack.iter().any(|s| s == "duckdb"));
        assert!(!stack.iter().any(|s| s.starts_with("@types/")));
        assert!(!stack.iter().any(|s| s == "ide-core"), "local workspace path crates should be skipped");
    }

    #[tokio::test]
    async fn meditation_prompt_and_plan_favor_reusable_global_tech_stack_knowledge() {
        let mut projects = BTreeMap::new();
        projects.insert(
            "p-api".into(),
            ScannedProject {
                project_key: "p-api".into(),
                project_name: "billing-api".into(),
                project_root: None,
                window_labels: vec!["main".into()],
                tech_stack: vec!["python".into(), "fastapi".into(), "sqlalchemy".into()],
            },
        );
        let ctx = ComparisonContext {
            projects: projects.clone(),
            sessions: Vec::new(),
            total_messages: 4,
            new_messages: 4,
            memories_section: String::new(),
            memories_compared: 0,
            compared_memories: Vec::new(),
            wiki_section: String::new(),
            wiki_pages_compared: 0,
            compared_wiki: Vec::new(),
            stack_topics: build_tech_stack_research_topics(&projects, &[], &[]),
            stack_references: Vec::new(),
            next_watermarks: HashMap::new(),
        };
        assert_eq!(ctx.stack_topics.len(), 1);
        assert_eq!(ctx.stack_topics[0].primary, "fastapi");
        assert_eq!(ctx.stack_topics[0].companion, "sqlalchemy");
        let (system, user) = build_meditation_prompts(&ReverieConfig::default(), &ctx);
        assert!(system.contains("ANTI-EPHEMERAL"));
        assert!(system.contains("FastAPI + SQLAlchemy"));
        assert!(system.contains("\"scope\": \"global\""));
        assert!(user.contains("techStack=[python, fastapi, sqlalchemy]"));
        assert!(user.contains("Tech-Stack Integration Topics to Research & Distill"));
        assert!(user.contains("How to integrate SQLAlchemy with FastAPI?"));
        assert!(looks_like_ephemeral_status_memory(
            "qa_old_bug",
            "Q: Why did ThoughtWorks have 285 threads, and how is it fixed?"
        ));
        assert!(!looks_like_ephemeral_status_memory(
            "qa_fastapi_sqlalchemy_session_management",
            "Q: How should SQLAlchemy sessions be managed in FastAPI?"
        ));

        // Once covered by an existing memory, the same stack pair is deduplicated out of research topics.
        let covered = vec![ReverieComparedMemory {
            key: "qa_fastapi_sqlalchemy_session_management".into(),
            scope: "global".into(),
            project_name: "Global".into(),
            origin: "auto".into(),
            author: AGENT_ID.into(),
        }];
        assert!(build_tech_stack_research_topics(&projects, &[], &covered).is_empty());

        // Monorepo subdirectory manifest detection works (e.g. backend/pyproject.toml + frontend/package.json).
        let mono = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(mono.path().join("backend")).unwrap();
        std::fs::create_dir_all(mono.path().join("frontend")).unwrap();
        std::fs::write(
            mono.path().join("backend/requirements.txt"),
            "fastapi==0.115.0\nsqlalchemy==2.0.36\n",
        )
        .unwrap();
        std::fs::write(
            mono.path().join("frontend/package.json"),
            r#"{"dependencies":{"react":"^19.0.0","zustand":"^5.0.0"}}"#,
        )
        .unwrap();
        let mono_stack = detect_project_tech_stack(mono.path());
        assert!(mono_stack.iter().any(|s| s == "fastapi"));
        assert!(mono_stack.iter().any(|s| s == "sqlalchemy"));
        assert!(mono_stack.iter().any(|s| s == "react"));
        assert!(mono_stack.iter().any(|s| s == "zustand"));

        // Applying a global reusable memory preserves generalizability and writes to __global__.
        let dir = tempfile::tempdir().unwrap();
        let host = TestReverieHost::new(dir.path());
        let plan = RawMeditationPlan {
            reflection: "Distilled reusable FastAPI + SQLAlchemy session recipe.".into(),
            hot_topics: vec!["fastapi".into(), "sqlalchemy".into()],
            memory_ops: vec![RawMemoryOp {
                action: "upsert".into(),
                scope: "global".into(),
                project_key: ide_store::memory::GLOBAL_PROJECT_KEY.into(),
                key: "qa_fastapi_sqlalchemy_session_management".into(),
                question: "How should SQLAlchemy sessions be managed in FastAPI?".into(),
                answer: "Yield a per-request Session/AsyncSession via Depends(get_db) and close it in finally.".into(),
                content: String::new(),
                generalizability: "Applies to FastAPI + SQLAlchemy 2.x web services.".into(),
                confidence: None,
                tags: vec!["fastapi".into(), "sqlalchemy".into()],
                reason: "Reusable framework integration pattern".into(),
            }],
            wiki_ops: Vec::new(),
        };
        let (changes, _, upserted, _, _, _, _) =
            apply_meditation_plan(host.as_ref(), &ReverieConfig::default(), "run-global", &projects, &plan, false)
                .unwrap();
        assert_eq!(upserted, 1);
        assert_eq!(changes[0].key, "fastapi_sqlalchemy_session_management");
        assert_eq!(changes[0].scope, "global");
        assert_eq!(changes[0].generalizability, "Applies to FastAPI + SQLAlchemy 2.x web services.");
        let repo = ide_store::memory::MemoryRepo::new(ide_store::memory_store(host.data_dir()));
        let rows = repo.list(Some(ide_store::memory::GLOBAL_PROJECT_KEY), false).unwrap();
        let saved = rows.iter().find(|r| r.key == "fastapi_sqlalchemy_session_management").unwrap();
        assert_eq!(saved.generalizability, "Applies to FastAPI + SQLAlchemy 2.x web services.");
    }

    #[test]
    fn cross_window_scan_covers_all_open_windows_and_agents_and_skips_reverie_tasks() {
        let dir_a = tempfile::tempdir().unwrap();
        let dir_b = tempfile::tempdir().unwrap();
        let dir_c = tempfile::tempdir().unwrap();
        let pk_a = ide_store::project_key(dir_a.path());
        let pk_b = ide_store::project_key(dir_b.path());
        let pk_c = ide_store::project_key(dir_c.path());

        let mut open = HashMap::new();
        open.insert(
            pk_a.clone(),
            OpenProjectInfo {
                name: "win-a".into(),
                root: dir_a.path().to_path_buf(),
                trusted: true,
                window_labels: vec!["main".into()],
            },
        );
        open.insert(
            pk_b.clone(),
            OpenProjectInfo {
                name: "win-b".into(),
                root: dir_b.path().to_path_buf(),
                trusted: true,
                window_labels: vec!["win-2".into()],
            },
        );
        open.insert(
            pk_c.clone(),
            OpenProjectInfo {
                name: "win-c-empty".into(),
                root: dir_c.path().to_path_buf(),
                trusted: true,
                window_labels: vec!["win-3".into()],
            },
        );

        let make_row = |pk: &str, id: &str, provider: &str, title: &str, updated_ms: f64| CrossProjectTaskRow {
            project_key: pk.to_owned(),
            id: id.to_owned(),
            updated_ms,
            metadata: json!({
                "task": { "id": id, "provider": provider, "title": title, "status": "ready" }
            }),
            entries: vec![AgentEntryRow {
                session_ord: 0,
                seq: 0,
                kind: "user".into(),
                role: Some("user".into()),
                text: Some(format!("Question in {title}")),
                payload: Value::Null,
                at: Some(updated_ms),
            }],
        };

        let rows = vec![
            make_row(&pk_a, "a1", "claude", "Session A1", 5000.0),
            make_row(&pk_a, "a2", "claude", "Session A2", 4900.0),
            make_row(&pk_a, "a3", "codex", "Session A3", 4800.0),
            make_row(&pk_b, "b1", "antigravity", "Session B1", 4000.0),
            make_row(&pk_a, "rev1", "antigravity", "ThoughtReverie Memory Consolidation", 9999.0),
        ];

        // With max_sessions = 3, fair round-robin must cover claude(win-a), codex(win-a), and antigravity(win-b),
        // skip ThoughtReverie proxy tasks, and still keep win-c-empty in scanned projects for Memory/Wiki comparison.
        let batch = build_scanned_sessions(rows, &open, |_| false, &HashMap::new(), 3, 2000);
        let ids: Vec<&str> = batch.sessions.iter().map(|s| s.task_id.as_str()).collect();
        assert!(!ids.contains(&"rev1"));
        assert!(ids.contains(&"a1"));
        assert!(ids.contains(&"a3"));
        assert!(ids.contains(&"b1"));
        assert!(batch.projects.contains_key(&pk_a));
        assert!(batch.projects.contains_key(&pk_b));
        assert!(batch.projects.contains_key(&pk_c));
    }

    #[test]
    fn reverie_config_sanitizes_validates_and_propagates_independent_proxy_to_tiers() {
        let mut cfg = ReverieConfig::default();
        assert_eq!(cfg.proxy.mode, ide_gateway::GatewayProxyMode::Inherit);
        assert!(cfg.proxy.validate().is_ok());

        cfg.proxy = GatewayProxyConfig {
            mode: ide_gateway::GatewayProxyMode::Custom,
            url: "   ".into(),
            no_proxy: String::new(),
        };
        assert!(cfg.clone().sanitized().proxy.validate().is_err());

        cfg.proxy = GatewayProxyConfig {
            mode: ide_gateway::GatewayProxyMode::Custom,
            url: " socks5://127.0.0.1:1080 ".into(),
            no_proxy: " localhost,127.0.0.1 ".into(),
        };
        let sanitized = cfg.sanitized();
        assert_eq!(sanitized.proxy.url, "socks5://127.0.0.1:1080");
        assert_eq!(sanitized.proxy.no_proxy, "localhost,127.0.0.1");
        assert!(sanitized.proxy.validate().is_ok());

        let l2_transport = sanitized.l2_layer.to_transport_config(&sanitized);
        let l3_transport = sanitized.l3_layer.to_transport_config(&sanitized);
        assert_eq!(l2_transport.proxy, sanitized.proxy);
        assert_eq!(l3_transport.proxy, sanitized.proxy);
    }
}
