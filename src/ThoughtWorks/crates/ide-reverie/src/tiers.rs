//! Multi-tier ThoughtReverie distillation pipelines (L1 -> L2 -> L3) with independent
//! per-layer scheduling, model/agent routing, reasoning compute controls, source literature
//! verification, optional web verification, and anti-overfitting guardrails.

use crate::{
    AGENT_ID, ReverieComparedMemory, ReverieConfig, ReverieExecutionStep, ReverieHost, ReverieMemoryChange,
    ReverieModelMode, ReveriePhase, ReverieRunDetail, ReverieRunRecord, ReverieRunStatus, ReverieScope,
    ReverieTrigger, SECRET_API_KEY, call_meditation_model_with_options, compact_message, format_qa_memory,
    normalize_memory_key, now_ms, run_blocking, truncate_chars,
};
use ide_agent::memory::MemoryStore;
use ide_agent::{MemoryLineageRef, MemoryOrigin, MemorySaveMeta, MemorySourceRef, MemoryTier};
use ide_core::error::ErrorKind;
use ide_core::{IdeError, IdeResult};
use ide_gateway::{ChatReasoningOptions, ModelProtocol};
use ide_store::agent_context::ContextSearchFilter;
use ide_store::memory::{AgentMemoryRow, GLOBAL_PROJECT_KEY, MemoryRepo, TIER_L1, TIER_L2, TIER_L3};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use specta::Type;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub(crate) const SECRET_API_KEY_L2: &str = "thought-reverie.custom-api-key.l2";
pub(crate) const SECRET_API_KEY_L3: &str = "thought-reverie.custom-api-key.l3";

const MAX_TIER_PROMPT_CHARS: usize = 34_000;
const MAX_SOURCE_LOOKUP_ITEMS: usize = 6;
const MAX_WEB_LOOKUP_ITEMS: usize = 3;

/// Which memory abstraction tier a ThoughtReverie cycle targets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum ReverieTier {
    /// Conversations & Wiki -> L1 surface memories (keeping primary literature links).
    #[default]
    L1,
    /// L1 -> L2 cross-verified pattern synthesis (on-demand source & web verification).
    L2,
    /// L2 -> L3 durable principles & mental models (deep reasoning, strict anti-overfitting).
    L3,
}

impl ReverieTier {
    pub fn as_memory_tier(self) -> MemoryTier {
        match self {
            Self::L1 => MemoryTier::L1,
            Self::L2 => MemoryTier::L2,
            Self::L3 => MemoryTier::L3,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::L1 => "L1",
            Self::L2 => "L2",
            Self::L3 => "L3",
        }
    }

    pub fn source_tier_str(self) -> &'static str {
        match self {
            Self::L1 => TIER_L1,
            Self::L2 => TIER_L1,
            Self::L3 => TIER_L2,
        }
    }

    pub fn target_tier_str(self) -> &'static str {
        match self {
            Self::L1 => TIER_L1,
            Self::L2 => TIER_L2,
            Self::L3 => TIER_L3,
        }
    }
}

/// Reasoning compute effort level configurable per ThoughtReverie tier.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum ReverieReasoningEffort {
    #[default]
    Auto,
    Low,
    Medium,
    High,
    Xhigh,
}

impl ReverieReasoningEffort {
    pub fn as_api_str(self) -> Option<&'static str> {
        match self {
            Self::Auto => None,
            Self::Low => Some("low"),
            Self::Medium => Some("medium"),
            Self::High => Some("high"),
            Self::Xhigh => Some("xhigh"),
        }
    }
}

/// Independent task configuration for L2 (L1 -> L2) and L3 (L2 -> L3) distillation pipelines.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase", default)]
pub struct ReverieLayerConfig {
    pub enabled: bool,
    pub interval_minutes: u32,
    pub only_when_idle: bool,
    /// Minimum unpromoted upstream memories required for a scheduled run.
    pub min_input_items: u32,
    pub model_mode: ReverieModelMode,
    /// `"route:<id>"`, `"<provider_id>/<model_id>"`, or `""` for auto-selection.
    pub gateway_target: String,
    pub proxy_agent_id: String,
    pub proxy_agent_model: String,
    pub custom_protocol: ModelProtocol,
    pub custom_base_url: String,
    pub custom_model: String,
    #[serde(default)]
    pub has_custom_api_key: bool,
    /// Reasoning effort level (`auto`, `low`, `medium`, `high`, `xhigh`).
    pub reasoning_effort: ReverieReasoningEffort,
    /// Optional extended thinking budget in tokens (`0` = provider default).
    pub thinking_budget_tokens: u32,
    pub temperature: f32,
    pub max_output_tokens: u32,
    /// Maximum upstream memories included in one distillation batch.
    pub max_inputs_per_run: u32,
    /// Maximum target-tier memories created/updated per run.
    pub max_outputs_per_run: u32,
    /// Retrieve linked primary source literature (sessions & wiki) when uncertain or verifying.
    pub allow_source_lookup: bool,
    /// Perform on-demand read-only web verification for uncertain / low-confidence claims.
    pub allow_web_search: bool,
    /// Anti-overfitting threshold: minimum corroborating upstream items/sources to promote.
    pub min_evidence_for_promotion: u32,
    pub custom_instructions: String,
}

impl Default for ReverieLayerConfig {
    fn default() -> Self {
        Self::default_l2()
    }
}

impl ReverieLayerConfig {
    pub fn default_l2() -> Self {
        Self {
            enabled: false,
            interval_minutes: 360,
            only_when_idle: true,
            min_input_items: 3,
            model_mode: ReverieModelMode::Gateway,
            gateway_target: String::new(),
            proxy_agent_id: String::new(),
            proxy_agent_model: String::new(),
            custom_protocol: ModelProtocol::OpenAi,
            custom_base_url: "https://api.openai.com/v1".into(),
            custom_model: "gpt-4o".into(),
            has_custom_api_key: false,
            reasoning_effort: ReverieReasoningEffort::Medium,
            thinking_budget_tokens: 4096,
            temperature: 0.25,
            max_output_tokens: 6144,
            max_inputs_per_run: 16,
            max_outputs_per_run: 6,
            allow_source_lookup: true,
            allow_web_search: true,
            min_evidence_for_promotion: 2,
            custom_instructions: String::new(),
        }
    }

    pub fn default_l3() -> Self {
        Self {
            enabled: false,
            interval_minutes: 1440,
            only_when_idle: true,
            min_input_items: 3,
            model_mode: ReverieModelMode::Gateway,
            gateway_target: String::new(),
            proxy_agent_id: String::new(),
            proxy_agent_model: String::new(),
            custom_protocol: ModelProtocol::OpenAi,
            custom_base_url: "https://api.openai.com/v1".into(),
            custom_model: "o3".into(),
            has_custom_api_key: false,
            reasoning_effort: ReverieReasoningEffort::High,
            thinking_budget_tokens: 12_288,
            temperature: 0.15,
            max_output_tokens: 8192,
            max_inputs_per_run: 12,
            max_outputs_per_run: 4,
            allow_source_lookup: true,
            allow_web_search: true,
            min_evidence_for_promotion: 2,
            custom_instructions: String::new(),
        }
    }

    pub fn sanitized(mut self) -> Self {
        self.interval_minutes = self.interval_minutes.clamp(5, 43_200);
        self.min_input_items = self.min_input_items.clamp(1, 200);
        self.gateway_target = self.gateway_target.trim().to_owned();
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
        self.max_inputs_per_run = self.max_inputs_per_run.clamp(1, 60);
        self.max_outputs_per_run = self.max_outputs_per_run.clamp(1, 20);
        self.min_evidence_for_promotion = self.min_evidence_for_promotion.clamp(1, 10);
        self.custom_instructions = self.custom_instructions.trim().chars().take(4000).collect();
        self
    }

    pub fn reasoning_options(&self) -> ChatReasoningOptions {
        ChatReasoningOptions {
            effort: self.reasoning_effort.as_api_str().map(str::to_owned),
            thinking_budget_tokens: (self.thinking_budget_tokens >= 1024).then_some(self.thinking_budget_tokens),
        }
    }

    /// Converts this layer's model settings into a transient [`ReverieConfig`] so it can reuse
    /// the shared Gateway / Custom / AgentProxy transport cleanly.
    pub fn to_transport_config(&self, base: &ReverieConfig) -> ReverieConfig {
        let mut cfg = base.clone();
        cfg.model_mode = self.model_mode;
        cfg.gateway_target = self.gateway_target.clone();
        cfg.proxy_agent_id = self.proxy_agent_id.clone();
        cfg.proxy_agent_model = self.proxy_agent_model.clone();
        cfg.custom_protocol = self.custom_protocol;
        cfg.custom_base_url = self.custom_base_url.clone();
        cfg.custom_model = self.custom_model.clone();
        cfg.has_custom_api_key = self.has_custom_api_key;
        cfg.reasoning_effort = self.reasoning_effort;
        cfg.thinking_budget_tokens = self.thinking_budget_tokens;
        cfg.temperature = self.temperature;
        cfg.max_output_tokens = self.max_output_tokens;
        cfg
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct RawTierDistillationPlan {
    reflection: String,
    hot_topics: Vec<String>,
    memory_ops: Vec<RawTierMemoryOp>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct RawTierMemoryOp {
    action: String,
    scope: String,
    project_key: String,
    key: String,
    question: String,
    answer: String,
    content: String,
    tags: Vec<String>,
    confidence: Option<f64>,
    generalizability: String,
    parent_keys: Vec<String>,
    source_refs: Vec<MemorySourceRef>,
    reason: String,
}

#[derive(Clone, Debug)]
pub(crate) struct VerificationSnippet {
    pub(crate) source: MemorySourceRef,
    pub(crate) excerpt: String,
}

/// Runs one L1 -> L2 or L2 -> L3 distillation cycle.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn execute_tier_distillation_cycle<H: ReverieHost>(
    host: &Arc<H>,
    tier: ReverieTier,
    run_id: &str,
    started_ms: f64,
    trigger: ReverieTrigger,
    config: &ReverieConfig,
    layer: &ReverieLayerConfig,
    active_project_root: Option<&Path>,
    origin_window: Option<&str>,
    origin_project_name: Option<&str>,
    origin_project_root: Option<&str>,
    live_detail: &Arc<Mutex<ReverieRunDetail>>,
    cancel: &CancellationToken,
    on_phase: impl Fn(ReveriePhase, String),
) -> IdeResult<(ReverieRunRecord, ReverieRunDetail)> {
    debug_assert!(matches!(tier, ReverieTier::L2 | ReverieTier::L3));
    let dry_run = trigger == ReverieTrigger::DryRun;
    let src_tier = tier.source_tier_str();
    let dst_tier = tier.target_tier_str();
    let src_label = if tier == ReverieTier::L2 { "L1" } else { "L2" };
    let dst_label = tier.label();

    // 1. Scan upstream memories (L1 for L2; L2 for L3) and existing target-tier memories.
    let scan_started = now_ms();
    push_step(
        live_detail,
        ReverieExecutionStep {
            id: "scan".into(),
            phase: ReveriePhase::Scanning,
            kind: "scan".into(),
            title: format!("Scan {src_label} memories for {dst_label} distillation"),
            status: "running".into(),
            started_ms: scan_started,
            duration_ms: 0,
            summary: format!("Checking unpromoted {src_label} entries in memory.duckdb…"),
            detail: None,
        },
    );
    on_phase(
        ReveriePhase::Scanning,
        format!("Scanning {src_label} memories for {dst_label} synthesis…"),
    );

    let filter_project_key = match config.scope {
        ReverieScope::AllProjects => None,
        ReverieScope::CurrentProject => active_project_root.map(ide_store::project_key),
    };
    let data_dir = host.data_dir().to_path_buf();
    let max_inputs = layer.max_inputs_per_run as usize;
    let (candidates, existing_target, all_l1_for_trace) = run_blocking(host.as_ref(), move || {
            let repo = MemoryRepo::new(ide_store::memory_store(&data_dir));
            let mut candidates =
                repo.list_promotion_candidates(src_tier, dst_tier, filter_project_key.as_deref(), max_inputs)?;
            // For manual/dry-run runs, if everything is already promoted, fall back to latest upstream items
            // so users can re-synthesize or refine higher tiers on demand.
            if candidates.is_empty() && trigger != ReverieTrigger::Scheduled {
                candidates = repo.list_by_tier(src_tier, filter_project_key.as_deref(), true, max_inputs)?;
            }
            let existing_target = repo.list_by_tier(dst_tier, filter_project_key.as_deref(), true, 60)?;
            let l1_all = if tier == ReverieTier::L3 {
                repo.list_by_tier(TIER_L1, filter_project_key.as_deref(), true, 120)?
            } else {
                Vec::new()
            };
            Ok((candidates, existing_target, l1_all))
        })
        .await?;

    if cancel.is_cancelled() {
        return Err(IdeError::new(ErrorKind::Cancelled, "meditation cancelled"));
    }

    let source_projects = distinct_memory_projects(&candidates);
    let compared_memories: Vec<ReverieComparedMemory> = existing_target
        .iter()
        .map(|m| ReverieComparedMemory {
            key: m.key.clone(),
            scope: if m.project_key == GLOBAL_PROJECT_KEY { "global".into() } else { "project".into() },
            project_name: m.project_name.clone(),
            origin: m.origin.clone(),
            author: m.author.clone(),
        })
        .collect();

    finish_step(
        live_detail,
        "scan",
        scan_started,
        format!("Loaded {} {src_label} candidate(s) & {} existing {dst_label} memor(y/ies)", candidates.len(), existing_target.len()),
        format!("Projects: {}", if source_projects.is_empty() { "Global".into() } else { source_projects.join(", ") }),
        Some(
            candidates
                .iter()
                .map(|c| format!("- [{} · conf {:.0}%] {} ({})", c.project_name, c.confidence * 100.0, c.key, c.source_refs.len()))
                .collect::<Vec<_>>()
                .join("\n"),
        ),
    );
    {
        let mut d = live_detail.lock();
        d.compared_memories = compared_memories.clone();
        d.run.tier = tier;
        d.run.sessions_scanned = candidates.len() as u32;
        d.run.memories_compared = existing_target.len() as u32;
        d.run.source_projects = source_projects.clone();
    }

    if candidates.is_empty()
        || (trigger == ReverieTrigger::Scheduled && (candidates.len() as u32) < layer.min_input_items)
    {
        let finished = now_ms();
        let reason = if candidates.is_empty() {
            format!("No {src_label} memories available to distill into {dst_label}.")
        } else {
            format!(
                "Skipped scheduled {dst_label} distillation: {} unpromoted {src_label} item(s) below threshold ({}).",
                candidates.len(),
                layer.min_input_items
            )
        };
        let rec = ReverieRunRecord {
            id: run_id.to_owned(),
            tier,
            trigger,
            status: ReverieRunStatus::Skipped,
            started_ms,
            finished_ms: Some(finished),
            duration_ms: (finished - started_ms).max(0.0) as u64,
            model_used: None,
            origin_window: origin_window.map(str::to_owned),
            origin_project_name: origin_project_name.map(str::to_owned),
            source_projects,
            source_agents: vec![AGENT_ID.to_owned()],
            sessions_scanned: candidates.len() as u32,
            messages_scanned: 0,
            new_messages_count: candidates.len() as u32,
            memories_compared: existing_target.len() as u32,
            wiki_pages_compared: 0,
            memory_upserted: 0,
            memory_deleted: 0,
            wiki_created: 0,
            wiki_updated: 0,
            input_tokens: None,
            output_tokens: None,
            reflection: Some(reason),
            hot_topics: Vec::new(),
            applied_memories: Vec::new(),
            applied_wiki: Vec::new(),
            error: None,
        };
        let mut detail = live_detail.lock().clone();
        detail.run = rec.clone();
        return Ok((rec, detail));
    }

    // 2. Source literature lookup + optional web verification when uncertain.
    let mut verifications: Vec<VerificationSnippet> = Vec::new();
    if layer.allow_source_lookup {
        let lookup_started = now_ms();
        push_step(
            live_detail,
            ReverieExecutionStep {
                id: "source_lookup".into(),
                phase: ReveriePhase::Comparing,
                kind: "compare_wiki".into(),
                title: format!("Trace linked primary literature for {dst_label} verification"),
                status: "running".into(),
                started_ms: lookup_started,
                duration_ms: 0,
                summary: "Inspecting linked chat sessions & LLM Wiki pages…".into(),
                detail: None,
            },
        );
        on_phase(ReveriePhase::Comparing, format!("Retrieving primary literature linked from {src_label}…"));

        let lookup_host = host.clone();
        let lookup_candidates = candidates.clone();
        let lookup_l1 = all_l1_for_trace.clone();
        let found_sources = run_blocking(host.as_ref(), move || {
            Ok(collect_primary_literature(lookup_host.as_ref(), &lookup_candidates, &lookup_l1))
        })
        .await
        .unwrap_or_default();

        finish_step(
            live_detail,
            "source_lookup",
            lookup_started,
            format!("Retrieved {} primary literature excerpt(s)", found_sources.len()),
            "Verified sessions & LLM Wiki references".into(),
            (!found_sources.is_empty()).then(|| {
                found_sources
                    .iter()
                    .map(|v| format!("- [{}] {}", v.source.kind, v.source.title))
                    .collect::<Vec<_>>()
                    .join("\n")
            }),
        );
        verifications.extend(found_sources);
    }

    if layer.allow_web_search && layer.model_mode != ReverieModelMode::AgentProxy {
        let uncertain_queries = collect_uncertain_web_queries(&candidates, MAX_WEB_LOOKUP_ITEMS);
        if !uncertain_queries.is_empty() {
            let web_started = now_ms();
            push_step(
                live_detail,
                ReverieExecutionStep {
                    id: "web_verify".into(),
                    phase: ReveriePhase::Comparing,
                    kind: "compare_memory".into(),
                    title: format!("Cross-check {} uncertain topic(s) against web references", uncertain_queries.len()),
                    status: "running".into(),
                    started_ms: web_started,
                    duration_ms: 0,
                    summary: "Running bounded read-only web verification…".into(),
                    detail: None,
                },
            );
            on_phase(ReveriePhase::Comparing, "Cross-checking uncertain claims against web references…".into());

            let web_hits = fetch_web_verifications(&uncertain_queries, &config.proxy, cancel).await;
            finish_step(
                live_detail,
                "web_verify",
                web_started,
                format!("Fetched {} web verification reference(s)", web_hits.len()),
                uncertain_queries.join(" · "),
                (!web_hits.is_empty()).then(|| {
                    web_hits
                        .iter()
                        .map(|v| format!("- {} ({})", v.source.title, v.source.uri.as_deref().unwrap_or("")))
                        .collect::<Vec<_>>()
                        .join("\n")
                }),
            );
            verifications.extend(web_hits);
        }
    }

    if cancel.is_cancelled() {
        return Err(IdeError::new(ErrorKind::Cancelled, "meditation cancelled"));
    }

    // 3. Call the layer's independent model / proxy agent with its own reasoning compute settings.
    let (system_prompt, user_prompt) = build_tier_prompts(tier, layer, &candidates, &existing_target, &verifications);
    let meditate_started = now_ms();
    push_step(
        live_detail,
        ReverieExecutionStep {
            id: "meditate".into(),
            phase: ReveriePhase::Meditating,
            kind: "llm_meditate".into(),
            title: format!("Synthesize {dst_label} memories ({:?} reasoning)", layer.reasoning_effort),
            status: "running".into(),
            started_ms: meditate_started,
            duration_ms: 0,
            summary: format!("Calling {} model for {src_label} -> {dst_label}…", dst_label),
            detail: None,
        },
    );
    {
        let mut d = live_detail.lock();
        d.prompt_preview = Some(truncate_chars(&user_prompt, 24_000));
    }
    on_phase(
        ReveriePhase::Meditating,
        format!("Meditating {src_label} → {dst_label} ({:?} reasoning)…", layer.reasoning_effort),
    );

    let transport_cfg = layer.to_transport_config(config);
    let secret_name = match tier {
        ReverieTier::L2 => SECRET_API_KEY_L2,
        ReverieTier::L3 => SECRET_API_KEY_L3,
        ReverieTier::L1 => SECRET_API_KEY,
    };
    let custom_api_key = host
        .get_secret(secret_name)
        .filter(|k| !k.trim().is_empty())
        .or_else(|| host.get_secret(SECRET_API_KEY));
    let reasoning = layer.reasoning_options();
    let allow_proxy_research = layer.allow_source_lookup || layer.allow_web_search;

    let response = call_meditation_model_with_options(
        host.as_ref(),
        origin_window,
        &transport_cfg,
        custom_api_key,
        &system_prompt,
        &user_prompt,
        layer.max_output_tokens,
        240,
        Some(&reasoning),
        allow_proxy_research,
        cancel,
    )
    .await?;

    {
        let mut d = live_detail.lock();
        d.raw_model_output = Some(truncate_chars(&response.text, 24_000));
        d.run.model_used = Some(response.model_used.clone());
        d.run.input_tokens = response.input_tokens;
        d.run.output_tokens = response.output_tokens;
    }

    let parsed = parse_tier_plan_checked(&response.text)?;
    let plan = parsed.plan;
    let repair_note = if parsed.repaired || !parsed.warnings.is_empty() {
        tracing::warn!(
            tier = dst_label,
            repaired = parsed.repaired,
            warnings = ?parsed.warnings,
            "ThoughtReverie tiered distillation normalized non-standard JSON output"
        );
        if parsed.repaired { " · repaired JSON" } else { " · normalized ops" }
    } else {
        ""
    };
    let step_detail = {
        let mut parts = Vec::new();
        if !plan.reflection.trim().is_empty() {
            parts.push(plan.reflection.trim().to_owned());
        }
        if !parsed.warnings.is_empty() {
            parts.push(format!("Validation notes:\n- {}", parsed.warnings.join("\n- ")));
        }
        (!parts.is_empty()).then(|| parts.join("\n\n"))
    };
    finish_step(
        live_detail,
        "meditate",
        meditate_started,
        format!("Model proposed {} {dst_label} memory update(s)", plan.memory_ops.len()),
        format!("{} · {} ms{repair_note}", response.model_used, response.latency_ms),
        step_detail,
    );

    // 4. Consolidate into dedicated `memory.duckdb` with lineage + source provenance + anti-overfitting checks.
    let consolidate_started = now_ms();
    push_step(
        live_detail,
        ReverieExecutionStep {
            id: "consolidate".into(),
            phase: ReveriePhase::Consolidating,
            kind: "apply_memory".into(),
            title: if dry_run {
                format!("Preview {dst_label} memory consolidation")
            } else {
                format!("Persist {dst_label} memories & lineage to memory.duckdb")
            },
            status: "running".into(),
            started_ms: consolidate_started,
            duration_ms: 0,
            summary: format!("Processing {} proposed op(s)…", plan.memory_ops.len()),
            detail: None,
        },
    );
    on_phase(
        ReveriePhase::Consolidating,
        format!("Persisting {dst_label} memories & cross-tier lineage…"),
    );

    let apply_host = host.clone();
    let apply_layer = layer.clone();
    let apply_candidates = candidates.clone();
    let apply_verifications = verifications.clone();
    let apply_plan = plan;
    let fallback_root = active_project_root.map(Path::to_path_buf);

    let (applied_memories, mem_upserted, mem_deleted, reflection, hot_topics) =
        run_blocking(host.as_ref(), move || {
            let (applied, upserted, deleted) = apply_tier_plan(
                apply_host.as_ref(),
                tier,
                &apply_layer,
                &apply_candidates,
                &apply_verifications,
                fallback_root.as_deref(),
                &apply_plan,
                dry_run,
            )?;
            let refl = (!apply_plan.reflection.trim().is_empty()).then(|| apply_plan.reflection.trim().to_owned());
            let topics = apply_plan
                .hot_topics
                .into_iter()
                .map(|t| t.trim().to_owned())
                .filter(|t| !t.is_empty())
                .take(10)
                .collect::<Vec<_>>();
            Ok((applied, upserted, deleted, refl, topics))
        })
        .await?;

    if !dry_run && (mem_upserted > 0 || mem_deleted > 0) {
        host.notify_memory_changed();
    }

    finish_step(
        live_detail,
        "consolidate",
        consolidate_started,
        if dry_run {
            format!("Previewed {} {dst_label} memory update(s)", applied_memories.len())
        } else {
            format!("Upserted {mem_upserted}, deleted {mem_deleted} {dst_label} memory item(s)")
        },
        format!("Lineage linked from {src_label} -> {dst_label}"),
        None,
    );

    let finished = now_ms();
    let rec = ReverieRunRecord {
        id: run_id.to_owned(),
        tier,
        trigger,
        status: ReverieRunStatus::Succeeded,
        started_ms,
        finished_ms: Some(finished),
        duration_ms: (finished - started_ms).max(0.0) as u64,
        model_used: Some(response.model_used),
        origin_window: origin_window.map(str::to_owned),
        origin_project_name: origin_project_name.map(str::to_owned),
        source_projects,
        source_agents: vec![AGENT_ID.to_owned()],
        sessions_scanned: candidates.len() as u32,
        messages_scanned: verifications.len() as u32,
        new_messages_count: candidates.len() as u32,
        memories_compared: existing_target.len() as u32,
        wiki_pages_compared: verifications.iter().filter(|v| v.source.kind == "wiki").count() as u32,
        memory_upserted: mem_upserted,
        memory_deleted: mem_deleted,
        wiki_created: 0,
        wiki_updated: 0,
        input_tokens: response.input_tokens,
        output_tokens: response.output_tokens,
        reflection,
        hot_topics,
        applied_memories,
        applied_wiki: Vec::new(),
        error: None,
    };

    let mut detail = live_detail.lock().clone();
    detail.origin_window = origin_window.map(str::to_owned);
    detail.origin_project_name = origin_project_name.map(str::to_owned);
    detail.origin_project_root = origin_project_root.map(str::to_owned);
    detail.run = rec.clone();
    Ok((rec, detail))
}

fn collect_primary_literature(
    host: &dyn ReverieHost,
    candidates: &[AgentMemoryRow],
    l1_rows: &[AgentMemoryRow],
) -> Vec<VerificationSnippet> {
    let mut out = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();

    // Collect direct source_refs plus (for L3) source_refs inherited via L2 -> L1 lineage.
    let l1_by_key: HashMap<(String, String), &AgentMemoryRow> = l1_rows
        .iter()
        .map(|r| ((r.project_key.clone(), r.key.to_ascii_lowercase()), r))
        .collect();

    let mut refs_to_check: Vec<(String, MemorySourceRef)> = Vec::new();
    for c in candidates {
        for s in &c.source_refs {
            refs_to_check.push((c.key.clone(), s.clone()));
        }
        for p in &c.parent_refs {
            if let Some(l1) = l1_by_key.get(&(p.project_key.clone(), p.key.to_ascii_lowercase())) {
                for s in &l1.source_refs {
                    refs_to_check.push((l1.key.clone(), s.clone()));
                }
            }
        }
    }

    let ctx_repo = host.agent_context();
    let wiki = host.wiki();

    for (hint_query, src) in refs_to_check {
        if out.len() >= MAX_SOURCE_LOOKUP_ITEMS {
            break;
        }
        let dedup = (src.kind.clone(), src.id.clone());
        if src.id.trim().is_empty() || !seen.insert(dedup) {
            continue;
        }
        match src.kind.as_str() {
            "wiki" => {
                if let Ok(Some(page)) = wiki.page(&src.id) {
                    out.push(VerificationSnippet {
                        excerpt: compact_message(&page.body, 700),
                        source: MemorySourceRef {
                            kind: "wiki".into(),
                            id: page.id,
                            title: page.title,
                            uri: src.uri,
                            excerpt: Some(compact_message(&page.summary, 220)),
                            project_key: src.project_key,
                            project_name: src.project_name,
                            recorded_ms: src.recorded_ms,
                        },
                    });
                }
            }
            "session" => {
                let query = if !src.title.trim().is_empty() { src.title.as_str() } else { hint_query.as_str() };
                let filter = ContextSearchFilter { project_key: src.project_key.clone(), ..Default::default() };
                if let Ok(hits) = ctx_repo.search(query, None, &filter, 4)
                    && let Some(hit) = hits.into_iter().find(|h| h.task_id == src.id || src.id.is_empty())
                {
                    out.push(VerificationSnippet {
                        excerpt: compact_message(&hit.snippet, 600),
                        source: MemorySourceRef {
                            kind: "session".into(),
                            id: hit.task_id,
                            title: hit.title,
                            uri: src.uri,
                            excerpt: Some(compact_message(&hit.snippet, 220)),
                            project_key: Some(hit.project_key),
                            project_name: Some(hit.project_name),
                            recorded_ms: Some(hit.matched_ms),
                        },
                    });
                }
            }
            _ => {
                if let Some(ex) = src.excerpt.as_deref().filter(|s| !s.trim().is_empty()) {
                    out.push(VerificationSnippet { excerpt: compact_message(ex, 500), source: src });
                }
            }
        }
    }
    out
}

fn build_clean_web_query(c: &AgentMemoryRow) -> String {
    const NOISE_TAGS: &[&str] = &["qa", "reverie", "l1", "l2", "l3", "reusable", "gotcha", "testing", "build"];
    let project_lower = c.project_name.trim().to_ascii_lowercase();
    let key_tokens: Vec<String> = c
        .key
        .split('_')
        .map(str::trim)
        .filter(|tok| {
            let lower = tok.to_ascii_lowercase();
            !lower.is_empty()
                && lower != "qa"
                && lower != "l1"
                && lower != "l2"
                && lower != "l3"
                && (project_lower.is_empty() || lower != project_lower)
        })
        .map(str::to_owned)
        .collect();
    let mut parts = key_tokens;
    for tag in &c.tags {
        let lower = tag.trim().to_ascii_lowercase();
        if lower.is_empty()
            || NOISE_TAGS.contains(&lower.as_str())
            || (!project_lower.is_empty() && lower == project_lower)
            || parts.iter().any(|p| p.eq_ignore_ascii_case(&lower))
        {
            continue;
        }
        parts.push(tag.trim().to_owned());
        if parts.len() >= 6 {
            break;
        }
    }
    parts.join(" ")
}

fn collect_uncertain_web_queries(candidates: &[AgentMemoryRow], max_items: usize) -> Vec<String> {
    let mut queries = Vec::new();
    for c in candidates {
        if queries.len() >= max_items {
            break;
        }
        let lower = c.content.to_ascii_lowercase();
        let uncertain = c.confidence < 0.78
            || lower.contains("todo")
            || lower.contains("uncertain")
            || lower.contains("verify")
            || lower.contains("maybe")
            || lower.contains("不确定")
            || lower.contains("待验证")
            || lower.contains("可能")
            || (c.tier == TIER_L1 && c.evidence_count <= 1 && c.source_refs.iter().all(|s| s.kind != "web"));
        if uncertain {
            let q = build_clean_web_query(c);
            if !q.is_empty() && !queries.contains(&q) {
                queries.push(q);
            }
        }
    }
    queries
}

pub(crate) async fn fetch_web_verifications(
    queries: &[String],
    proxy: &ide_gateway::GatewayProxyConfig,
    cancel: &CancellationToken,
) -> Vec<VerificationSnippet> {
    let fallback = ide_core::proxy_settings::proxy_for(ide_core::proxy_settings::ProxyScope::Agent);
    let Ok(client) = ide_gateway::build_http_client_with_proxy(
        reqwest::Client::builder()
            .timeout(Duration::from_secs(4))
            .user_agent("ThoughtWorks-ThoughtReverie/1.0"),
        proxy,
        &fallback,
    ) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for q in queries {
        if cancel.is_cancelled() {
            break;
        }
        let req = client
            .get("https://api.duckduckgo.com/")
            .query(&[("q", q.as_str()), ("format", "json"), ("no_html", "1"), ("skip_disambig", "1")]);
        let resp = tokio::select! {
            _ = cancel.cancelled() => break,
            res = req.send() => match res {
                Ok(r) if r.status().is_success() => r,
                _ => continue,
            }
        };
        let Ok(body) = resp.json::<Value>().await else { continue };
        let abstract_text = body.get("AbstractText").and_then(Value::as_str).unwrap_or("").trim();
        let heading = body.get("Heading").and_then(Value::as_str).unwrap_or(q.as_str()).trim();
        let abstract_url = body.get("AbstractURL").and_then(Value::as_str).unwrap_or("").trim();
        if !abstract_text.is_empty() {
            out.push(VerificationSnippet {
                excerpt: compact_message(abstract_text, 500),
                source: MemorySourceRef {
                    kind: "web".into(),
                    id: if abstract_url.is_empty() { q.clone() } else { abstract_url.to_owned() },
                    title: heading.to_owned(),
                    uri: (!abstract_url.is_empty()).then(|| abstract_url.to_owned()),
                    excerpt: Some(compact_message(abstract_text, 220)),
                    project_key: None,
                    project_name: None,
                    recorded_ms: Some(now_ms()),
                },
            });
            continue;
        }
        if let Some(first_topic) = body
            .get("RelatedTopics")
            .and_then(Value::as_array)
            .and_then(|arr| arr.iter().find(|t| t.get("Text").and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty())))
        {
            let text = first_topic.get("Text").and_then(Value::as_str).unwrap_or("").trim();
            let uri = first_topic.get("FirstURL").and_then(Value::as_str).unwrap_or("").trim();
            out.push(VerificationSnippet {
                excerpt: compact_message(text, 400),
                source: MemorySourceRef {
                    kind: "web".into(),
                    id: if uri.is_empty() { q.clone() } else { uri.to_owned() },
                    title: format!("Web: {q}"),
                    uri: (!uri.is_empty()).then(|| uri.to_owned()),
                    excerpt: Some(compact_message(text, 200)),
                    project_key: None,
                    project_name: None,
                    recorded_ms: Some(now_ms()),
                },
            });
        }
    }
    out
}

fn build_tier_prompts(
    tier: ReverieTier,
    layer: &ReverieLayerConfig,
    candidates: &[AgentMemoryRow],
    existing_target: &[AgentMemoryRow],
    verifications: &[VerificationSnippet],
) -> (String, String) {
    let (src_label, dst_label, role_guidance) = match tier {
        ReverieTier::L2 => (
            "L1",
            "L2",
            "You are synthesizing **L2 (Cross-Verified Reusable Patterns & Tech-Stack Playbooks)** from surface L1 memories.\n\
             - Group related L1 observations into cohesive, **general, reusable engineering patterns, framework/library integration \
               guides** (e.g., FastAPI + SQLAlchemy session lifecycle, Three.js shader hooks, DuckDB write concurrency), or \
               transferable root-cause models.\n\
             - **Prefer `scope: \"global\"` (`projectKey: \"__global__\"`)** whenever the synthesized pattern applies across \
               projects using the same framework/language/library stack; only keep `scope: \"project\"` for durable repo-specific contracts.\n\
             - Cross-check any uncertain or conflicting L1 claims against the linked primary literature and web references below.\n\
             - **Reject Ephemeral & Overfit Entries**: Do NOT promote already-fixed one-off bug recaps, PR changelogs, narrow \
               file-specific workarounds, or current-state implementation snapshots into L2. Frame every promoted L2 entry in \
               timeless how-to / best-practice Q&A form.\n\
             - Always list the exact `parentKeys` (L1 keys) that justify each L2 entry, calibrate `confidence` honestly (0.50-0.98), \
               and write a concise `generalizability` boundary stating which stacks/contexts it applies to and when it does NOT apply.",
        ),
        ReverieTier::L3 | ReverieTier::L1 => (
            "L2",
            "L3",
            "You are distilling **L3 (Deep, Project-Agnostic Engineering Principles & Mental Models)** from L2 patterns.\n\
             - Think deeply and thoroughly: extract durable, high-leverage design principles, invariants, trade-off frameworks, \
               and cross-project architectural mental models (`scope: \"global\"` / `projectKey: \"__global__\"` by default).\n\
             - **Strict Anti-Overfitting & Anti-Ephemeral Discipline**:\n\
               1. Reject single-incident heuristics, already-fixed bug recaps, brittle parameter values, or project-specific workarounds.\n\
               2. Require multi-L2 corroboration (`parentKeys` referencing distinct L2 patterns) and verify against primary literature when needed.\n\
               3. Every L3 entry MUST articulate clear `generalizability` boundaries: preconditions, trade-offs, and explicit counter-examples / exceptions where the principle should NOT be applied.\n\
               4. Prefer refining/updating an existing L3 principle over proliferating redundant principles.",
        ),
    };

    let mut system = format!(
        "You are **ThoughtReverie ({src_label} → {dst_label} Distillation Engine)** inside ThoughtWorks IDE.\n\n\
         {role_guidance}\n\n\
         MINIMUM EVIDENCE THRESHOLD: {} corroborating upstream memory/source(s) preferred per promoted entry.\n\
         MAX OUTPUT UPDATES: {}.\n\
         Respond ONLY with a single valid JSON object matching this exact schema (no prose outside JSON):\n\
         {{\n\
           \"reflection\": \"Concise synthesis summary of what was elevated and what was intentionally NOT promoted to avoid overfitting\",\n\
           \"hotTopics\": [\"topic1\", \"topic2\"],\n\
           \"memoryOps\": [\n\
             {{\n\
               \"action\": \"upsert\" | \"delete\",\n\
               \"scope\": \"project\" | \"global\",\n\
               \"projectKey\": \"<projectKey or __global__>\",\n\
               \"key\": \"snake_case_key\",\n\
               \"question\": \"Core question or decision trigger\",\n\
               \"answer\": \"Clear, structured synthesis\",\n\
               \"tags\": [\"tag1\", \"tag2\"],\n\
               \"confidence\": 0.88,\n\
               \"generalizability\": \"Applies when ...; avoid/override when ...\",\n\
               \"parentKeys\": [\"upstream_key_1\", \"upstream_key_2\"],\n\
               \"reason\": \"Why this synthesis generalizes beyond single events\"\n\
             }}\n\
           ]\n\
         }}",
        layer.min_evidence_for_promotion, layer.max_outputs_per_run
    );
    if !layer.custom_instructions.is_empty() {
        system.push_str("\n\nAdditional user instructions:\n");
        system.push_str(&layer.custom_instructions);
    }

    let mut user = format!("## Upstream {src_label} Memories ({} items)\n", candidates.len());
    for c in candidates {
        let srcs = c
            .source_refs
            .iter()
            .take(3)
            .map(|s| format!("[{}] {}", s.kind, s.title))
            .collect::<Vec<_>>()
            .join("; ");
        let block = format!(
            "- key=`{}` | projectKey=`{}` ({}) | conf={:.2} | ev={} | tags=[{}]{}\n  {}\n",
            c.key,
            c.project_key,
            c.project_name,
            c.confidence,
            c.evidence_count,
            c.tags.join(", "),
            if srcs.is_empty() { String::new() } else { format!(" | sources=[{srcs}]") },
            compact_message(&c.content, 650).replace('\n', "\n  "),
        );
        if user.len() + block.len() > MAX_TIER_PROMPT_CHARS / 2 {
            break;
        }
        user.push_str(&block);
    }

    user.push_str(&format!("\n## Existing {dst_label} Memories (for deduplication & refinement)\n"));
    if existing_target.is_empty() {
        user.push_str("(None yet.)\n");
    } else {
        for m in existing_target.iter().take(25) {
            let block = format!(
                "- key=`{}` | projectKey=`{}` ({}) | conf={:.2} | boundary=`{}`\n  {}\n",
                m.key,
                m.project_key,
                m.project_name,
                m.confidence,
                compact_message(&m.generalizability, 140),
                compact_message(&m.content, 300).replace('\n', "\n  "),
            );
            if user.len() + block.len() > (MAX_TIER_PROMPT_CHARS * 3) / 4 {
                break;
            }
            user.push_str(&block);
        }
    }

    if !verifications.is_empty() {
        user.push_str("\n## Linked Primary Literature & Web Verification Excerpts\n");
        for v in verifications {
            let block = format!(
                "- [{}] `{}`{}: {}\n",
                v.source.kind,
                v.source.title,
                v.source.uri.as_deref().map(|u| format!(" ({u})")).unwrap_or_default(),
                v.excerpt.replace('\n', " ")
            );
            if user.len() + block.len() > MAX_TIER_PROMPT_CHARS {
                break;
            }
            user.push_str(&block);
        }
    }

    (system, user)
}

#[cfg(test)]
fn parse_tier_plan(raw: &str) -> IdeResult<RawTierDistillationPlan> {
    parse_tier_plan_checked(raw).map(|p| p.plan)
}

fn parse_tier_plan_checked(raw: &str) -> IdeResult<crate::json_repair::ParsedJsonPlan<RawTierDistillationPlan>> {
    crate::json_repair::parse_and_validate(
        raw,
        "ThoughtReverie tiered distillation output was not valid JSON",
        convert_and_validate_tier_plan,
    )
}

fn convert_and_validate_tier_plan(val: &Value) -> Result<(RawTierDistillationPlan, Vec<String>), String> {
    use crate::json_repair::{
        get_field, is_meaningful_memory_text, normalize_memory_action, unwrap_plan_object, value_to_confidence,
        value_to_source_refs, value_to_string_list, value_to_text,
    };

    const PLAN_KEYS: &[&str] = &["reflection", "hotTopics", "hot_topics", "memoryOps", "memory_ops", "memories", "ops", "updates"];
    let mut warnings = Vec::new();

    let (reflection, hot_topics, raw_ops_slice): (String, Vec<String>, Vec<Value>) =
        if let Some(obj) = unwrap_plan_object(val, PLAN_KEYS) {
            let reflection = value_to_text(get_field(obj, &["reflection", "summary"]));
            let hot_topics = value_to_string_list(get_field(obj, &["hotTopics", "hot_topics", "topics"]), 10);
            let ops_val = get_field(obj, &["memoryOps", "memory_ops", "memories", "operations", "ops", "updates"]);
            let raw_ops = match ops_val {
                Some(Value::Array(arr)) => arr.clone(),
                Some(Value::Object(_)) => {
                    warnings.push("Wrapped single memoryOp object into array".into());
                    vec![ops_val.unwrap().clone()]
                }
                Some(Value::Null) | None => Vec::new(),
                Some(_) => {
                    warnings.push("Ignored non-array memoryOps field".into());
                    Vec::new()
                }
            };
            (reflection, hot_topics, raw_ops)
        } else if let Some(arr) = val.as_array() {
            let looks_like_ops = !arr.is_empty()
                && arr.iter().any(|item| {
                    item.as_object()
                        .is_some_and(|m| get_field(m, &["key", "id", "question", "answer", "content"]).is_some())
                });
            if !looks_like_ops {
                return Err("JSON array does not contain ThoughtReverie memoryOps objects".into());
            }
            warnings.push("Converted top-level JSON array into memoryOps list".into());
            (String::new(), Vec::new(), arr.clone())
        } else {
            return Err("JSON object is missing ThoughtReverie plan fields (reflection / memoryOps)".into());
        };

    let mut memory_ops: Vec<RawTierMemoryOp> = Vec::new();
    let mut seen_keys: HashSet<(String, String)> = HashSet::new();
    let mut skipped = 0usize;

    for item in raw_ops_slice {
        let Some(map) = item.as_object() else {
            skipped += 1;
            continue;
        };
        let raw_key = value_to_text(get_field(map, &["key", "id", "slug", "name"]));
        let key = normalize_memory_key(&raw_key);
        if key.is_empty() {
            skipped += 1;
            continue;
        }
        let question = value_to_text(get_field(map, &["question", "q", "title"]));
        let answer = value_to_text(get_field(map, &["answer", "a", "body", "guidance"]));
        let content = value_to_text(get_field(map, &["content", "text"]));
        let formatted = format_qa_memory(&question, &answer, &content);
        let raw_action = value_to_text(get_field(map, &["action", "op", "operation"]));
        let Some(action) = normalize_memory_action(&raw_action, !formatted.is_empty()) else {
            skipped += 1;
            continue;
        };
        if action == "upsert" && !is_meaningful_memory_text(&formatted) {
            skipped += 1;
            continue;
        }

        let scope = value_to_text(get_field(map, &["scope"]));
        let project_key = value_to_text(get_field(map, &["projectKey", "project_key", "project"]));
        let dedup_scope = if scope.eq_ignore_ascii_case("global")
            || project_key.eq_ignore_ascii_case(GLOBAL_PROJECT_KEY)
            || project_key.eq_ignore_ascii_case("global")
            || (scope.is_empty() && project_key.is_empty())
        {
            GLOBAL_PROJECT_KEY.to_owned()
        } else {
            project_key.to_ascii_lowercase()
        };
        if !seen_keys.insert((dedup_scope, key.clone())) {
            warnings.push(format!("Deduplicated repeated memory op for key `{key}`"));
            continue;
        }

        memory_ops.push(RawTierMemoryOp {
            action: action.to_owned(),
            scope,
            project_key,
            key,
            question,
            answer,
            content,
            tags: value_to_string_list(get_field(map, &["tags", "labels"]), 12),
            confidence: value_to_confidence(get_field(map, &["confidence", "score"])),
            generalizability: value_to_text(get_field(
                map,
                &["generalizability", "boundary", "applicability", "applicabilityBoundary"],
            )),
            parent_keys: value_to_string_list(
                get_field(map, &["parentKeys", "parent_keys", "parents", "evidenceKeys", "upstreamKeys"]),
                16,
            ),
            source_refs: value_to_source_refs(get_field(map, &["sourceRefs", "source_refs", "sources"])),
            reason: value_to_text(get_field(map, &["reason", "rationale", "justification"])),
        });
    }

    if skipped > 0 {
        warnings.push(format!("Skipped {skipped} invalid or non-mutating memory op(s) during validation"));
    }

    Ok((RawTierDistillationPlan { reflection, hot_topics, memory_ops }, warnings))
}

#[allow(clippy::too_many_arguments)]
fn apply_tier_plan(
    host: &dyn ReverieHost,
    tier: ReverieTier,
    layer: &ReverieLayerConfig,
    candidates: &[AgentMemoryRow],
    verifications: &[VerificationSnippet],
    fallback_root: Option<&Path>,
    plan: &RawTierDistillationPlan,
    dry_run: bool,
) -> IdeResult<(Vec<ReverieMemoryChange>, u32, u32)> {
    let mem_db = ide_store::memory_store(host.data_dir());
    apply_tier_plan_to_store(&mem_db, tier, layer, candidates, verifications, fallback_root, plan, dry_run)
}

#[allow(clippy::too_many_arguments)]
fn apply_tier_plan_to_store(
    mem_db: &ide_store::Store,
    tier: ReverieTier,
    layer: &ReverieLayerConfig,
    candidates: &[AgentMemoryRow],
    verifications: &[VerificationSnippet],
    fallback_root: Option<&Path>,
    plan: &RawTierDistillationPlan,
    dry_run: bool,
) -> IdeResult<(Vec<ReverieMemoryChange>, u32, u32)> {
    let mem_repo = MemoryRepo::new(mem_db.clone());
    let candidate_by_lower: HashMap<String, &AgentMemoryRow> =
        candidates.iter().map(|c| (c.key.to_ascii_lowercase(), c)).collect();
    let project_roots: HashMap<String, (String, PathBuf)> = candidates
        .iter()
        .filter(|c| !c.project_root.is_empty())
        .map(|c| (c.project_key.clone(), (c.project_name.clone(), PathBuf::from(&c.project_root))))
        .collect();

    let mut applied = Vec::new();
    let mut upserted = 0u32;
    let mut deleted = 0u32;
    let src_tier = tier.source_tier_str();
    let mem_tier = tier.as_memory_tier();
    let now = now_ms();

    for op in plan.memory_ops.iter().take(layer.max_outputs_per_run as usize) {
        let key = normalize_memory_key(&op.key);
        if key.is_empty() {
            continue;
        }
        let is_global = op.scope.eq_ignore_ascii_case("global")
            || op.project_key.eq_ignore_ascii_case(GLOBAL_PROJECT_KEY)
            || op.project_key.eq_ignore_ascii_case("global")
            || (op.scope.trim().is_empty() && op.project_key.trim().is_empty());

        let (project_key, project_name, target_root) = if is_global {
            (GLOBAL_PROJECT_KEY.to_owned(), "Global".to_owned(), None)
        } else if let Some((name, root)) = project_roots.get(op.project_key.trim()) {
            (op.project_key.trim().to_owned(), name.clone(), Some(root.clone()))
        } else if let Some((pk, (name, root))) = project_roots.iter().next() {
            (pk.clone(), name.clone(), Some(root.clone()))
        } else {
            (GLOBAL_PROJECT_KEY.to_owned(), "Global".to_owned(), None)
        };
        let scope_label = if project_key == GLOBAL_PROJECT_KEY { "global".to_owned() } else { "project".to_owned() };

        if op.action.eq_ignore_ascii_case("delete") {
            let existing = mem_repo.list(Some(&project_key), false).unwrap_or_default();
            if let Some(row) = existing.into_iter().find(|r| r.key.eq_ignore_ascii_case(&key))
                && !row.origin.eq_ignore_ascii_case("manual")
            {
                if !dry_run {
                    if let Err(err) = mem_repo.delete(&project_key, &key) {
                        tracing::warn!(project_key = %project_key, key = %key, error = %err, "ThoughtReverie failed to delete tiered memory");
                        continue;
                    }
                }
                deleted += 1;
                applied.push(ReverieMemoryChange {
                    action: "delete".into(),
                    scope: scope_label,
                    project_key,
                    project_name,
                    key,
                    tier,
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
        if !op.action.is_empty() && !op.action.eq_ignore_ascii_case("upsert") {
            continue;
        }

        let question = op.question.trim().to_owned();
        let answer = op.answer.trim().to_owned();
        let formatted = format_qa_memory(&question, &answer, op.content.trim());
        if formatted.is_empty() {
            continue;
        }

        // Resolve parent_refs against upstream candidates and aggregate inherited source literature.
        let mut parent_refs: Vec<MemoryLineageRef> = Vec::new();
        let mut parent_keys_resolved: Vec<String> = Vec::new();
        let mut merged_sources: Vec<MemorySourceRef> = op.source_refs.clone();
        let mut inherited_evidence: u32 = 0;

        for raw_pk in &op.parent_keys {
            let norm = raw_pk.trim().to_ascii_lowercase();
            if let Some(parent) = candidate_by_lower.get(&norm) {
                if !parent_keys_resolved.iter().any(|k| k.eq_ignore_ascii_case(&parent.key)) {
                    parent_keys_resolved.push(parent.key.clone());
                    parent_refs.push(MemoryLineageRef {
                        project_key: parent.project_key.clone(),
                        key: parent.key.clone(),
                        tier: src_tier.to_owned(),
                        relation: if tier == ReverieTier::L3 { "abstracted_from".into() } else { "distilled_from".into() },
                        weight: parent.confidence.clamp(0.4, 1.0),
                    });
                    inherited_evidence = inherited_evidence.saturating_add(parent.evidence_count.max(1) as u32);
                    for s in &parent.source_refs {
                        if !merged_sources.iter().any(|e| e.kind == s.kind && e.id == s.id) && merged_sources.len() < 8 {
                            merged_sources.push(s.clone());
                        }
                    }
                }
            }
        }
        // Attach any web verification references gathered in this cycle.
        for v in verifications {
            if v.source.kind == "web"
                && !merged_sources.iter().any(|e| e.kind == v.source.kind && e.id == v.source.id)
                && merged_sources.len() < 10
            {
                merged_sources.push(v.source.clone());
            }
        }

        let evidence_count = inherited_evidence.max(parent_refs.len() as u32).max(1);
        // Anti-overfitting calibration: attenuate confidence if evidence is below min_evidence_for_promotion.
        let mut confidence = op
            .confidence
            .filter(|c| c.is_finite())
            .map(|c| c.clamp(0.1, 0.99))
            .unwrap_or(if tier == ReverieTier::L3 { 0.86 } else { 0.80 });
        if (parent_refs.len() as u32) < layer.min_evidence_for_promotion && evidence_count < layer.min_evidence_for_promotion {
            confidence = confidence.min(0.72);
        }

        let mut tags: Vec<String> = op
            .tags
            .iter()
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty())
            .collect();
        let tier_tag = tier.target_tier_str();
        for req in [tier_tag, "reverie"] {
            if !tags.iter().any(|t| t.eq_ignore_ascii_case(req)) {
                tags.push(req.to_owned());
            }
        }

        let generalizability = op.generalizability.trim().to_owned();
        let source_refs_count = merged_sources.len() as u32;

        if !dry_run {
            let cwd = target_root
                .as_deref()
                .or(fallback_root)
                .unwrap_or_else(|| Path::new("."));
            let store = MemoryStore::with_store(mem_db.clone(), cwd);
            let target_arg = if project_key == GLOBAL_PROJECT_KEY {
                Some(GLOBAL_PROJECT_KEY)
            } else {
                Some("project")
            };
            if let Err(err) = store.save_tiered(
                target_arg,
                &key,
                &formatted,
                tags.clone(),
                None,
                MemoryOrigin::Auto,
                AGENT_ID,
                MemorySaveMeta {
                    tier: mem_tier,
                    confidence: Some(confidence),
                    evidence_count: Some(evidence_count),
                    generalizability: Some(generalizability.clone()),
                    source_refs: merged_sources,
                    parent_refs,
                    distilled_ms: Some(now),
                },
            ) {
                tracing::warn!(project_key = %project_key, key = %key, error = %err, "ThoughtReverie failed to persist tiered memory");
                continue;
            }
        }

        upserted += 1;
        applied.push(ReverieMemoryChange {
            action: "upsert".into(),
            scope: scope_label,
            project_key,
            project_name,
            key,
            tier,
            question: if question.is_empty() { op.key.clone() } else { question },
            answer: if answer.is_empty() { formatted } else { answer },
            tags,
            reason: op.reason.trim().to_owned(),
            confidence: Some(confidence),
            evidence_count: Some(evidence_count),
            generalizability,
            parent_keys: parent_keys_resolved,
            source_refs_count,
        });
    }

    Ok((applied, upserted, deleted))
}

fn distinct_memory_projects(rows: &[AgentMemoryRow]) -> Vec<String> {
    let mut out = Vec::new();
    for r in rows {
        if !r.project_name.is_empty() && !out.contains(&r.project_name) {
            out.push(r.project_name.clone());
        }
    }
    out
}

fn push_step(live_detail: &Arc<Mutex<ReverieRunDetail>>, step: ReverieExecutionStep) {
    live_detail.lock().steps.push(step);
}

fn finish_step(
    live_detail: &Arc<Mutex<ReverieRunDetail>>,
    id: &str,
    started_ms: f64,
    title: String,
    summary: String,
    detail: Option<String>,
) {
    let finished = now_ms();
    let mut guard = live_detail.lock();
    if let Some(step) = guard.steps.iter_mut().find(|s| s.id == id) {
        step.status = "completed".into();
        step.duration_ms = (finished - started_ms).max(0.0) as u64;
        step.title = title;
        step.summary = summary;
        step.detail = detail;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_l1_row(key: &str, project_key: &str, project_name: &str, src_id: &str) -> AgentMemoryRow {
        AgentMemoryRow {
            project_key: project_key.into(),
            project_name: project_name.into(),
            project_root: format!("/repo/{project_name}"),
            key: key.into(),
            content: format!("Q: Why {key}?\nA: Observed detail for {key}."),
            tags: vec!["l1".into(), "test".into()],
            origin: "auto".into(),
            author: AGENT_ID.into(),
            updated_ms: 1_700_000_000_000,
            tier: TIER_L1.into(),
            confidence: 0.78,
            evidence_count: 1,
            generalizability: String::new(),
            source_refs: vec![MemorySourceRef {
                kind: "session".into(),
                id: src_id.into(),
                title: format!("Session {src_id}"),
                uri: None,
                excerpt: None,
                project_key: Some(project_key.into()),
                project_name: Some(project_name.into()),
                recorded_ms: Some(1_700_000_000_000.0),
            }],
            parent_refs: Vec::new(),
            distilled_ms: 1_700_000_000_000,
        }
    }

    #[test]
    fn tier_promotion_records_lineage_inherits_sources_and_attenuates_low_evidence() {
        let mem_db = ide_store::memory_shared();
        let repo = MemoryRepo::new(mem_db.clone());
        let l1_a = make_l1_row("qa_db_lock_a", "proj-1", "ThoughtWorks", "sess-1");
        let l1_b = make_l1_row("qa_db_lock_b", "proj-1", "ThoughtWorks", "sess-2");
        repo.upsert(&l1_a, None).unwrap();
        repo.upsert(&l1_b, None).unwrap();

        let layer_l2 = ReverieLayerConfig::default_l2();
        let plan = RawTierDistillationPlan {
            reflection: "Synthesized recurring lock pattern and flagged a single-source hypothesis.".into(),
            hot_topics: vec!["duckdb".into(), "concurrency".into()],
            memory_ops: vec![
                RawTierMemoryOp {
                    action: "upsert".into(),
                    scope: "project".into(),
                    project_key: "proj-1".into(),
                    key: "pattern_duckdb_writer".into(),
                    question: "How should concurrent DuckDB writes be coordinated?".into(),
                    answer: "Serialize writes per connection handle and avoid mixing write locks across databases."
                        .into(),
                    content: String::new(),
                    tags: vec!["duckdb".into()],
                    confidence: Some(0.92),
                    generalizability: "Applies to embedded DuckDB stores with multi-threaded readers/writers.".into(),
                    parent_keys: vec!["qa_db_lock_a".into(), "qa_db_lock_b".into()],
                    source_refs: Vec::new(),
                    reason: "Backed by two independent L1 observations.".into(),
                },
                RawTierMemoryOp {
                    action: "upsert".into(),
                    scope: "project".into(),
                    project_key: "proj-1".into(),
                    key: "tentative_single_source".into(),
                    question: "Single-session hypothesis?".into(),
                    answer: "Only seen once; must not overfit.".into(),
                    content: String::new(),
                    tags: vec!["duckdb".into()],
                    confidence: Some(0.95),
                    generalizability: "Only observed in one workspace.".into(),
                    parent_keys: vec!["qa_db_lock_a".into()],
                    source_refs: Vec::new(),
                    reason: "Single evidence should be confidence-capped.".into(),
                },
            ],
        };

        let verifications = vec![VerificationSnippet {
            source: MemorySourceRef {
                kind: "web".into(),
                id: "https://duckdb.org/docs/connect/concurrency".into(),
                title: "DuckDB Concurrency Docs".into(),
                uri: Some("https://duckdb.org/docs/connect/concurrency".into()),
                excerpt: Some("Single writer process with MVCC.".into()),
                project_key: None,
                project_name: None,
                recorded_ms: Some(1_700_000_010_000.0),
            },
            excerpt: "Single writer process with MVCC.".into(),
        }];

        let (applied, upserted, deleted) = apply_tier_plan_to_store(
            &mem_db,
            ReverieTier::L2,
            &layer_l2,
            &[l1_a, l1_b],
            &verifications,
            None,
            &plan,
            false,
        )
        .expect("apply_tier_plan_to_store L2");

        assert_eq!(upserted, 2);
        assert_eq!(deleted, 0);
        assert_eq!(applied.len(), 2);

        let l2_rows = repo.list_by_tier(TIER_L2, None, true, 50).unwrap();
        assert_eq!(l2_rows.len(), 2);

        let strong = l2_rows.iter().find(|r| r.key == "pattern_duckdb_writer").unwrap();
        assert_eq!(strong.tier, TIER_L2);
        assert!(strong.confidence >= 0.90, "expected >=0.90, got {}", strong.confidence);
        assert_eq!(strong.evidence_count, 2);
        assert_eq!(strong.parent_refs.len(), 2);
        assert!(strong.source_refs.iter().any(|s| s.kind == "session" && s.id == "sess-1"));
        assert!(strong.source_refs.iter().any(|s| s.kind == "session" && s.id == "sess-2"));
        assert!(strong.source_refs.iter().any(|s| s.kind == "web"));
        assert!(strong.generalizability.contains("embedded DuckDB"));

        let tentative = l2_rows.iter().find(|r| r.key == "tentative_single_source").unwrap();
        assert!(tentative.confidence <= 0.72 + 1e-6, "expected <=0.72, got {}", tentative.confidence);
        assert_eq!(tentative.evidence_count, 1);

        let edges = repo.list_all_lineage().unwrap();
        assert_eq!(edges.len(), 3);
    }

    #[test]
    fn clean_web_query_strips_qa_project_and_tier_noise() {
        let mut row = make_l1_row("qa_toytown_fastapi_sqlalchemy_session", "proj-1", "toytown", "sess-1");
        row.confidence = 0.70;
        row.tags = vec!["qa".into(), "toytown".into(), "fastapi".into(), "sqlalchemy".into(), "reverie".into(), "l1".into()];
        let queries = collect_uncertain_web_queries(&[row], 3);
        assert_eq!(queries, vec!["fastapi sqlalchemy session"]);
    }

    #[test]
    fn parse_tier_plan_repairs_non_standard_json_and_validates_ops() {
        let raw = r#"Let me review the L2 patterns first (`{"checked": 2}`).

```json
{
  // L3 synthesis with trailing commas, null fields, snake_case, string sourceRefs & skip op
  "reflection": "Elevated one durable principle; skipped weak heuristic.",
  "hot_topics": "architecture, duckdb, architecture",
  "memory_ops": [
    {
      "action": "upsert",
      "scope": null,
      "project_key": "__global__",
      "key": "Principle: Single Writer\n",
      "question": "How to manage embedded DB locks?",
      "answer": "Keep one host process owning the write lock; use regex \d+ for IDs
and avoid sharing locks across sidecars.",
      "tags": "duckdb, tauri, #architecture",
      "confidence": "91%",
      "generalizability": null,
      "parent_keys": ["pattern_duckdb_writer"],
      "source_refs": ["wiki:db-arch", "https://duckdb.org/docs"],
      "reason": "Corroborated across two patterns.",
    },
    {
      "action": "upsert",
      "scope": "global",
      "project_key": "__global__",
      "key": "principle_single_writer",
      "question": "Duplicate key should be deduplicated",
      "answer": "Should not appear twice in the same batch."
    },
    {
      "action": "skip",
      "key": "should_not_be_upserted",
      "question": "Non-mutating action?",
      "answer": "Must be filtered out instead of upserted."
    },
  ],
}
```"#;

        let parsed = parse_tier_plan_checked(raw).expect("non-standard JSON should repair and validate");
        assert!(parsed.repaired);
        assert_eq!(parsed.plan.hot_topics, vec!["architecture", "duckdb"]);
        assert_eq!(parsed.plan.memory_ops.len(), 1);

        let op = &parsed.plan.memory_ops[0];
        assert_eq!(op.action, "upsert");
        assert_eq!(op.key, "principle_single_writer");
        assert_eq!(op.confidence, Some(0.91));
        assert_eq!(op.tags, vec!["duckdb", "tauri", "architecture"]);
        assert_eq!(op.source_refs.len(), 2);
        assert_eq!(op.source_refs[0].kind, "wiki");
        assert_eq!(op.source_refs[1].kind, "web");
        assert!(parsed.warnings.iter().any(|w| w.contains("Skipped 1")));
    }

    #[test]
    fn parse_tier_plan_rejects_unrelated_json() {
        let raw = r#"{"error": "upstream timeout", "code": 504}"#;
        let err = parse_tier_plan(raw).unwrap_err();
        assert!(err.message.contains("not valid JSON"));
    }
}
