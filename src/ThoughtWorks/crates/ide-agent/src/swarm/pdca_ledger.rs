//! Account once per session/prompt, at the swarm's home window. Context occupancy
//! and the task's last-turn stats are snapshots, not a stream of billable usage.

use super::{AgentManager, AgentTaskSwarm, pdca::SwarmPdcaRound};
use crate::{Task, memory};
use ide_core::{IdeError, IdeResult};
use ide_jsonrpc::RpcError;
use serde_json::Value;
use std::sync::Arc;

/// Owned by one request. It can finish after Act, a stop, or a member removal.
pub(crate) struct PdcaPrompt {
    home: Arc<AgentManager>,
    id: String,
    started_ms: f64,
    round: u32,
}

impl Task {
    pub(crate) fn pdca_prompt(&self) -> Option<PdcaPrompt> {
        let seat = self.state.lock().task.swarm.clone()?;
        // The scheduler holds runs while reading task state. Never invert those locks.
        let manager = self.shared.orchestrator.read().upgrade().or_else(|| self.shared.swarm_mcp.manager())?;
        manager.begin_pdca_prompt(&seat, &self.id)
    }
}

impl AgentManager {
    fn begin_pdca_prompt(self: &Arc<Self>, seat: &AgentTaskSwarm, task: &str) -> Option<PdcaPrompt> {
        let id = &seat.swarm_id;
        let home = if self.has_swarm(id) { self.clone() } else { self.swarm_home(id)? };
        let (started_ms, round) = {
            let runs = home.swarms.runs.lock();
            let swarm = &runs.get(id)?.swarm;
            let state = swarm.pdca.as_ref().filter(|state| state.active())?;
            let member = swarm.member(&seat.member)?;
            // create_with_meta can start a prompt before the task id is published.
            if member.removed || member.task.as_deref().is_some_and(|expected| expected != task) {
                return None;
            }
            (state.started_ms, state.round)
        };
        Some(PdcaPrompt { home, id: id.clone(), started_ms, round })
    }

    /// The coordinator's project owns the memory, even for a cross-window team.
    /// Never hold a swarm/task lock across a DuckDB call or an await.
    pub(super) async fn write_pdca_memory(
        &self,
        swarm_id: &str,
        started_ms: f64,
        round: &SwarmPdcaRound,
    ) -> IdeResult<String> {
        if round.improvement.trim().is_empty() || round.round == 0 {
            return Err(IdeError::invalid("A PDCA memory needs a round and an improvement"));
        }
        let root = {
            let runs = self.swarms.runs.lock();
            let run = runs.get(swarm_id).ok_or_else(|| IdeError::not_found("the swarm no longer exists"))?;
            run.swarm
                .project_root
                .as_ref()
                .map_or_else(|| self.shared.paths.project_root.clone(), |root| root.0.clone())
        };
        let dir = crate::app_state_dir(&self.shared.paths).to_owned();
        let key = format!("swarm_pdca_{swarm_id}_{}_round_{}", started_ms as u64, round.round);
        let mut content = format!("Improvement: {}\nConclusion: {}", round.improvement, round.conclusion);
        if !round.feedback.is_empty() {
            content.push_str(&format!("\nFeedback: {}", round.feedback));
        }
        tokio::task::spawn_blocking(move || {
            let store = ide_store::memory_store(&dir);
            // memory_store can fall back to a process-local database. A success
            // reported in the persisted board must survive a restart as well.
            if !store.is_persistent() || store.is_read_only() {
                return Err(IdeError::unavailable(
                    "Project Memory is not writable or persistent. Retry after recovery.",
                ));
            }
            let saved = memory::save_with_store(
                store,
                &root,
                None,
                &key,
                &content,
                vec!["swarm".into(), "pdca".into()],
                None,
                memory::MemoryOrigin::Auto,
                "swarm-coordinator",
            )?;
            Ok(saved.key)
        })
        .await
        .map_err(|error| IdeError::internal(format!("Could not write PDCA memory: {error}")))?
    }
}

impl PdcaPrompt {
    pub(crate) async fn settle(self, result: &Result<Value, RpcError>) {
        let (tokens, incomplete) = prompt_tokens(result);
        if let Err(error) = tokio::task::spawn_blocking(move || {
            let mut runs = self.home.swarms.runs.lock();
            let Some(run) = runs.get_mut(&self.id) else { return };
            let Some(state) = run.swarm.pdca.as_mut() else { return };
            if state.started_ms != self.started_ms || !state.add_usage(self.round, tokens, incomplete) {
                return;
            }
            self.home.swarms.save_state(&run.swarm);
            self.home.emit_swarm(&run.swarm);
            self.home.swarms.kick.notify_one();
        })
        .await
        {
            tracing::warn!("settling PDCA token usage: {error}");
        }
    }
}

fn prompt_tokens(result: &Result<Value, RpcError>) -> (u64, bool) {
    let value = match result {
        Ok(value) | Err(RpcError::Server { data: Some(value), .. }) => value,
        _ => return (0, true),
    };
    if let Some(tokens) = value.pointer("/_meta/thoughtworks/pdcaTokens").and_then(Value::as_u64) {
        return (tokens, value.pointer("/_meta/thoughtworks/incomplete").and_then(Value::as_bool).unwrap_or(true));
    }
    let usage = &value["usage"];
    if let Some(total) = usage["totalTokens"].as_u64().filter(|t| *t > 0) {
        return (total, false);
    }
    // ACP cachedReadTokens and thoughtTokens are already included in input/output.
    let input = usage["inputTokens"].as_u64();
    let output = usage["outputTokens"].as_u64();
    let total = input.unwrap_or_default().saturating_add(output.unwrap_or_default());
    (total, total == 0 || input.is_none() || output.is_none())
}
