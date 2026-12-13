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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::swarm::{SWARM_SCHEMA_VERSION, SwarmPdcaConfig, SwarmPdcaState, Swarms};
    use serde_json::json;
    use std::{fs, path::Path, sync::atomic::AtomicBool};

    #[derive(Default)]
    struct MeteredAgent(std::sync::OnceLock<ide_jsonrpc::Peer>);

    impl crate::native::Shim for MeteredAgent {
        fn attach(&self, peer: ide_jsonrpc::Peer) {
            let _ = self.0.set(peer);
        }
    }

    impl ide_jsonrpc::Handler for MeteredAgent {
        fn on_request(&self, method: &str, params: Value) -> Result<Value, (i64, String)> {
            match method {
                "initialize" => Ok(json!({"protocolVersion": 1})),
                "session/new" => Ok(json!({"sessionId": "test-session"})),
                "session/prompt" => Ok(json!({
                    "stopReason":"end_turn",
                    "_meta":crate::pdca_usage_meta(&params, (125, false))
                })),
                _ => Err((-32601, method.into())),
            }
        }

        fn on_notification(&self, _: &str, _: Value) {}
    }

    fn manager(root: &Path, data: &Path, owns_swarm: bool) -> Arc<AgentManager> {
        fs::create_dir_all(root).unwrap();
        let store_dir = root.join("agents/project");
        if owns_swarm {
            let folder = super::super::dir_for(&store_dir).join("test");
            fs::create_dir_all(&folder).unwrap();
            let pdca = SwarmPdcaState::new(
                SwarmPdcaConfig { enabled: true, max_rounds: Some(2), ..Default::default() },
                123.0,
            )
            .unwrap();
            let swarm = json!({
                "id": "test", "version": SWARM_SCHEMA_VERSION, "title": "test", "coordinator": "c",
                "state": "running", "createdMs": 123, "head": 0, "pdca": pdca,
                "members": [
                    {"name":"coordinator", "task":"c", "provider":"codex"},
                    {"name":"worker", "task":"w", "provider":"claude", "window":"other"}
                ]
            });
            fs::write(folder.join("state.json"), swarm.to_string()).unwrap();
        }
        Arc::new(AgentManager::with_connector(
            crate::AgentPaths {
                project_root: root.to_owned(),
                store_dir,
                worktrees_dir: root.join("worktrees"),
                models_file: data.join("agents/models.json"),
                cli_dir: root.join("cli"),
                catalogs: Arc::default(),
                custom_agents_dir: None,
                home_dir: Some(root.to_owned()),
                env_secrets: None,
            },
            tokio::runtime::Handle::current(),
            Arc::new(|_, _, client, _| Ok(crate::native::serve(Arc::new(MeteredAgent::default()), client))),
        ))
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn task_prompt_credits_identical_consecutive_requests_once_each() {
        let tmp = tempfile::tempdir().unwrap();
        let home = manager(&tmp.path().join("home"), &tmp.path().join("data"), false);
        home.start_swarms();
        let prompt = crate::AgentPrompt { text: "check".into(), ..Default::default() };
        let task = home
            .create(crate::NewAgentTask {
                provider: "codex".into(),
                prompt: prompt.clone(),
                swarm: true,
                swarm_pdca: Some(SwarmPdcaConfig { enabled: true, max_rounds: Some(2), ..Default::default() }),
                ..Default::default()
            })
            .await
            .unwrap();
        let id = task.swarm.unwrap().swarm_id;
        let handle = home.task(&task.id).unwrap();
        for expected in [125, 250] {
            if expected == 250 {
                home.prompt(&task.id, prompt.clone(), false).await.unwrap();
            }
            tokio::time::timeout(std::time::Duration::from_secs(15), async {
                while handle.state.lock().busy {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            let snapshot = home.task_snapshot(&task.id).unwrap();
            assert_eq!(snapshot.status, crate::AgentStatus::Ready, "{:?}", snapshot.error);
            assert_eq!(snapshot.stats.tokens, None);
            let runs = home.swarms.runs.lock();
            let state = runs[&id].swarm.pdca.as_ref().unwrap();
            assert_eq!(state.tokens, expected);
            assert!(!state.tokens_incomplete);
        }
    }

    #[test]
    fn acp_counts_each_component_once_and_marks_missing_or_partial_reports() {
        let usage = |v| prompt_tokens(&Ok(json!({"usage": v})));
        assert_eq!(
            usage(json!({"inputTokens": 100, "outputTokens": 35, "cachedReadTokens": 90, "thoughtTokens": 5})),
            (135, false)
        );
        assert_eq!(usage(json!({"inputTokens": 100, "outputTokens": 35, "totalTokens": 150})), (150, false));
        assert_eq!(usage(json!({"inputTokens": 80})), (80, true));
        assert_eq!(usage(json!({"used": 45000, "size": 60000})), (0, true));
        assert_eq!(usage(json!({"cachedReadTokens": 50})), (0, true));
        assert_eq!(prompt_tokens(&Err(RpcError::Closed)), (0, true));
        let data = json!({"_meta":{"thoughtworks":{"pdcaTokens": 90, "incomplete": true}}});
        let failed = RpcError::Server { code: -1, message: "aborted".into(), data: Some(data) };
        assert_eq!(prompt_tokens(&Err(failed)), (90, true));
    }

    #[tokio::test]
    async fn concurrent_windows_charge_originating_round_and_restore_without_replay() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("data");
        let home = manager(&tmp.path().join("home"), &data, true);
        let other = manager(&tmp.path().join("worker"), &data, false);
        let dispatcher = Arc::new(crate::AgentDispatcher::new());
        for (name, mgr) in [("main", &home), ("other", &other)] {
            mgr.attach_dispatcher(name, dispatcher.clone());
            dispatcher.register(
                name,
                mgr.shared.paths.project_root.clone(),
                false,
                Arc::new(AtomicBool::new(true)),
                mgr,
            );
        }
        let seat = |name: &str| AgentTaskSwarm { swarm_id: "test".into(), member: name.into() };
        let coordinator = seat("coordinator");
        let worker = seat("worker");
        assert!(home.begin_pdca_prompt(&worker, "stale").is_none());
        let c = home.begin_pdca_prompt(&coordinator, "c").unwrap();
        let w = other.begin_pdca_prompt(&worker, "w").unwrap();
        {
            let mut runs = home.swarms.runs.lock();
            let state = runs.get_mut("test").unwrap().swarm.pdca.as_mut().unwrap();
            state.round = 2;
            state.rounds.push(SwarmPdcaRound { round: 2, ..Default::default() });
        }
        let same = Ok(json!({"usage":{"inputTokens":80,"outputTokens":20}}));
        tokio::join!(c.settle(&same), w.settle(&same));
        other.begin_pdca_prompt(&worker, "w").unwrap().settle(&same).await;
        home.begin_pdca_prompt(&coordinator, "c").unwrap().settle(&Ok(json!({}))).await;
        let restored = Swarms::load(home.swarms.dir.clone());
        let runs = restored.runs.lock();
        let state = runs["test"].swarm.pdca.as_ref().unwrap();
        assert_eq!(state.tokens, 300);
        assert!(state.tokens_incomplete);
        assert_eq!(state.rounds[0].tokens, 200);
        assert!(!state.rounds[0].tokens_incomplete);
        assert_eq!(state.rounds[1].tokens, 100);
        assert!(state.rounds[1].tokens_incomplete);
        assert!(!other.has_swarm("test"));
    }

    #[tokio::test]
    async fn disabled_and_legacy_swarms_skip_metering_but_inflight_prompts_still_settle() {
        let tmp = tempfile::tempdir().unwrap();
        let home = manager(tmp.path(), &tmp.path().join("data"), true);
        let seat = AgentTaskSwarm { swarm_id: "test".into(), member: "coordinator".into() };
        let active = home.begin_pdca_prompt(&seat, "c").unwrap();
        home.swarms.runs.lock().get_mut("test").unwrap().swarm.pdca.as_mut().unwrap().config.enabled = false;
        assert!(home.begin_pdca_prompt(&seat, "c").is_none());
        active.settle(&Ok(json!({"usage":{"totalTokens": 88}}))).await;
        let state = home.swarms.runs.lock().get_mut("test").unwrap().swarm.pdca.take().unwrap();
        assert_eq!(state.tokens, 88);
        assert!(home.begin_pdca_prompt(&seat, "c").is_none());
    }

    #[tokio::test]
    async fn project_memory_recovers_from_failed_open_and_retries_upsert_the_same_key() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("home");
        let data = tmp.path().join("data");
        let project = tmp.path().join("attached");
        fs::create_dir_all(&project).unwrap();
        let home = manager(&root, &data, true);
        home.swarms.runs.lock().get_mut("test").unwrap().swarm.project_root = Some(ide_core::IpcPath(project.clone()));
        let mut round = SwarmPdcaRound {
            round: 1,
            improvement: "保留复现步骤".into(),
            conclusion: "同步已验证".into(),
            feedback: "再验证重载".into(),
            ..Default::default()
        };
        // The shared store falls back to RAM when its DuckDB file cannot open.
        let path = data.join("memory.duckdb");
        fs::create_dir_all(&path).unwrap();
        let error = home.write_pdca_memory("test", 123.0, &round).await.unwrap_err();
        assert!(error.message.contains("persistent"), "{error}");
        fs::remove_dir(&path).unwrap();
        let key = home.write_pdca_memory("test", 123.0, &round).await.unwrap();
        assert_eq!(home.write_pdca_memory("test", 123.0, &round).await.unwrap(), key);
        let read = |root: &Path| memory::list_with_store(ide_store::memory_store(&data), root, false);
        let saved = read(&project);
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].key, key);
        assert_eq!(saved[0].origin, memory::MemoryOrigin::Auto);
        assert_eq!(saved[0].author, "swarm-coordinator");
        for text in [&round.improvement, &round.conclusion, &round.feedback] {
            assert!(saved[0].content.contains(text));
        }
        assert!(read(&root).is_empty());
        round.round = 2;
        assert_ne!(home.write_pdca_memory("test", 123.0, &round).await.unwrap(), key);
        assert!(path.is_file());
        assert_eq!(read(&project).len(), 2);
    }
}
