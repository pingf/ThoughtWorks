use super::*;
use pdca::{PdcaStep, SwarmPdcaPhase as Phase};

pub(super) fn configured(
    existing: Option<&SwarmPdcaState>,
    config: Option<SwarmPdcaConfig>,
) -> IdeResult<Option<SwarmPdcaState>> {
    let Some(config) = config else { return Ok(existing.cloned()) };
    config.validate()?;
    if let Some(mut state) = existing.cloned() {
        if state.config != config {
            state.configure(config, crate::now_ms())?;
        }
        Ok(Some(state))
    } else if config.enabled {
        SwarmPdcaState::new(config, crate::now_ms()).map(Some)
    } else {
        Ok(None)
    }
}

impl AgentManager {
    pub(super) fn update_swarm_options(
        &self,
        run: &mut Run,
        mode: Option<SwarmMode>,
        config: Option<SwarmPdcaConfig>,
    ) -> IdeResult<Option<String>> {
        let mode = mode.unwrap_or(run.swarm.mode);
        let next = configured(run.swarm.pdca.as_ref(), config)?;
        let changed = run.swarm.pdca != next;
        if changed && run.swarm.state == SwarmState::Done {
            return Err(IdeError::invalid("cannot change PDCA on a completed swarm"));
        }
        if mode == run.swarm.mode && !changed {
            return Ok(None);
        }
        let previous = std::mem::replace(&mut run.swarm.pdca, next);
        let result = if run.swarm.mode != mode {
            self.change_swarm_mode(run, mode)
        } else {
            self.swarms.write_state(&run.swarm).map(|()| {
                self.emit_swarm(&run.swarm);
                self.swarms.kick.notify_one();
            })
        };
        if let Err(e) = result {
            run.swarm.pdca = previous;
            return Err(e);
        }
        Ok(Some(run.swarm.guide()))
    }
}

const GUIDE: &str = r#"
PDCA is enabled. Before starting or resuming, read swarm{action:"status"} for the current round, phase, feedback, usage and limits. Only you may advance it. The following sequence takes precedence over the general start and finish rules. Call swarm{action:"pdca", round:N, phase:..., ...} with these top-level fields, once per phase:
1. phase:"plan", plan: clarify the request, scope, acceptance checks, dependencies and owners first. On later rounds explain what changed in response to the prior feedback.
2. During Do, use add, track and mentions. Run independent tasks in parallel and dependent tasks in order. Track each outcome this round (reopen reused ids). Review bound reports, accept or cancel with a reason. Wait for dispatches to settle and every worker to become idle before Check and Act. Then submit phase:"do", execution: summarize actual assignments, changes, commits, evidence and cancellations.
3. phase:"check", verification: consolidate verification of the integrated result against the plan. Record commands, outcomes, gaps, failures and causes. Complete all tracked work first.
4. phase:"act", improvement: write a reusable lesson for shared project Memory, conclusion: judge the outcome and remaining risks, decision:"finish" or "continue". For continue include feedback: concrete changes for the next plan. Never include secrets in Memory. If saving fails retry swarm{action:"pdca",round:N,retryMemory:true}.
A limit overrides continuation. Act closes the swarm or wakes you for the next Plan. End your turn after a continuation. On exit tell the user the outcome, limits reached and unresolved work. Do not close via post_message [done]."#;

impl AgentSwarm {
    pub(super) fn enabled_pdca(&self) -> Option<&SwarmPdcaState> {
        self.pdca.as_ref().filter(|p| p.config.enabled)
    }

    pub(super) fn guide(&self) -> String {
        let mut guide = coordinator_guide(self.mode);
        if let Some(state) = self.enabled_pdca() {
            if state.active() {
                guide.push_str(GUIDE);
                guide.push_str(&format!(
                    "\nPDCA round {}, phase {:?}. Exit limits: {}",
                    state.round,
                    state.phase,
                    json!(state.config)
                ));
            } else {
                guide.push_str("\nPDCA has finished. Check swarm status for the outcome. Do not dispatch more work.");
            }
        }
        guide
    }

    pub(super) fn pdca_status(&self) -> Option<String> {
        let state = self.enabled_pdca()?;
        // Bound status size even for long runs limited only by time or tokens.
        let recent = &state.rounds[state.rounds.len().saturating_sub(2)..];
        let pending: Vec<_> =
            state.rounds.iter().filter(|r| r.decision.is_some() && r.memory_id.is_none()).map(|r| r.round).collect();
        Some(format!(
            "PDCA: {}",
            json!({
                "phase": state.phase, "round": state.round, "config": state.config,
                "tokens": state.tokens, "tokensIncomplete": state.tokens_incomplete,
                "elapsedMs": state.elapsed_ms, "exitReason": state.exit_reason,
                "recentRounds": recent, "unsavedMemoryRounds": pending
            })
        ))
    }

    // Check again at the commit point after async placement, Git sync or a lock handoff.
    pub(super) fn pdca_dispatch(&self) -> IdeResult<()> {
        let Some(state) = self.enabled_pdca() else { return Ok(()) };
        if self.state != SwarmState::Running || state.phase != Phase::Do || limit_due(state) {
            return Err(IdeError::invalid(
                "PDCA allows dispatch and track only during Do. Check swarm status and submit the current plan first.",
            ));
        }
        Ok(())
    }

    pub(super) fn check_pdca_post(&self, post: &SwarmPost) -> IdeResult<()> {
        let Some(state) = self.enabled_pdca() else { return Ok(()) };
        if self.state != SwarmState::Running || !state.active() || limit_due(state) {
            return Err(IdeError::invalid("PDCA is stopped or finished"));
        }
        if post.author == COORDINATOR && post.kind == Some(SwarmPostKind::Done) {
            return Err(IdeError::invalid("PDCA requires verification and Act to finish. Check swarm status."));
        }
        if post.mentions.iter().any(|m| m != COORDINATOR) {
            self.pdca_dispatch()?;
        }
        Ok(())
    }
}

fn limit_due(state: &SwarmPdcaState) -> bool {
    state.config.max_tokens.is_some_and(|n| state.tokens >= u64::from(n))
        || state.config.max_hours.is_some_and(|h| crate::now_ms() - state.started_ms >= f64::from(h) * 3_600_000.0)
}

impl AgentManager {
    /// Observe wall time even when no workers have started. Stop dispatch under the board
    /// lock, then cancel turns outside it (task callbacks can return to this manager).
    pub(super) fn observe_pdca(&self, id: &str) {
        let tasks: Vec<_> = {
            let mut runs = self.swarms.runs.lock();
            let Some(run) = runs.get_mut(id) else { return };
            let Some(state) = run.swarm.pdca.as_mut().filter(|s| s.config.enabled) else { return };
            let phase = match (state.phase, state.rounds.last()) {
                // configure() may already have closed the snapshot after a limit was lowered.
                (Phase::Finished, Some(r)) if r.plan.is_empty() => Phase::Plan,
                (Phase::Finished, Some(r)) if r.execution.is_empty() => Phase::Do,
                (Phase::Finished, Some(r)) if r.verification.is_empty() => Phase::Check,
                (Phase::Finished, _) => Phase::Act,
                (phase, _) => phase,
            };
            let prior = state.elapsed_ms;
            state.observe(crate::now_ms());
            if state.phase != Phase::Finished || run.swarm.state == SwarmState::Done {
                if (state.elapsed_ms / 10_000.0).floor() != (prior / 10_000.0).floor() {
                    self.emit_swarm(&run.swarm);
                }
                return;
            }
            let Some(reason) = state.exit_reason else { return };
            let round = state.round;
            run.swarm.state = SwarmState::Done;
            for seen in run.seen.values_mut() {
                seen.delivery = delivery::Delivery::default();
                seen.broadcast = true;
            }
            self.post_locked(
                run,
                SYSTEM_AUTHOR,
                &format!(
                    "[PDCA] Round {round} interrupted during {phase:?} by {reason:?}. Open items remain unverified."
                ),
            );
            run.swarm
                .members
                .iter()
                .filter(|m| !m.removed)
                .filter_map(|m| Some((m.task.clone()?, m.window.clone())))
                .collect()
        };
        for (task, window) in tasks {
            if let Err(e) = self.member_cancel(&task, window.as_deref()) {
                tracing::debug!("PDCA cancelling {task}: {e}");
            }
        }
    }

    /// The snapshot is authoritative. A crash between the Act snapshot and its board post
    /// is repaired on tick. Only the coordinator may be woken by free-form feedback.
    fn ensure_pdca_feedback(&self, run: &mut Run) -> IdeResult<()> {
        let Some(state) = run.swarm.enabled_pdca() else { return Ok(()) };
        if state.phase != Phase::Plan || state.round <= 1 || run.swarm.state != SwarmState::Running {
            return Ok(());
        }
        let prefix = format!("@coordinator [PDCA] Plan round {}.", state.round);
        if run.posts.iter().rev().any(|p| p.author == SYSTEM_AUTHOR && p.text.starts_with(&prefix)) {
            return Ok(());
        }
        let Some(previous) = state.rounds.iter().rev().nth(1) else { return Ok(()) };
        let text = format!(
            "{prefix} Replan with this feedback and submit swarm(action=pdca, phase=plan, round={}, plan=...). Read swarm status for the full prior report.\n{}",
            state.round, previous.feedback
        );
        let mut post = run.prepare_post(SYSTEM_AUTHOR, &text, vec![]);
        post.mentions = vec![COORDINATOR.into()];
        self.record_post(run, post, None)?;
        Ok(())
    }

    pub(super) async fn recover_pdca(&self, id: &str) {
        let pending = {
            let mut runs = self.swarms.runs.lock();
            let Some(run) = runs.get_mut(id) else { return };
            if let Err(e) = self.ensure_pdca_feedback(run) {
                tracing::warn!("posting PDCA feedback in {id}: {e}");
            }
            run.swarm.pdca.as_ref().and_then(|s| {
                s.rounds
                    .iter()
                    .find(|r| r.decision.is_some() && r.memory_id.is_none() && r.memory_error.is_none())
                    .map(|r| r.round)
            })
        };
        if let Some(round) = pending
            && let Err(e) = self.save_pdca_memory(id, round, false).await
        {
            tracing::warn!("saving PDCA memory in {id}: {e}");
        }
    }

    async fn save_pdca_memory(&self, id: &str, round: u32, retry: bool) -> IdeResult<String> {
        // Serialize retries with recovery, without holding the runs lock across storage I/O.
        let _guard = self.swarms.memory_write.lock().await;
        let (started, report) = {
            let runs = self.swarms.runs.lock();
            let state =
                runs.get(id).and_then(|r| r.swarm.pdca.as_ref()).ok_or_else(|| IdeError::invalid("no PDCA history"))?;
            let report = state
                .rounds
                .iter()
                .find(|r| r.round == round && r.decision.is_some())
                .ok_or_else(|| IdeError::invalid("only a completed Act can be saved"))?;
            if let Some(key) = &report.memory_id {
                return Ok(format!("Round {round} saved to project Memory {key}."));
            }
            if !retry && let Some(error) = &report.memory_error {
                return Ok(memory_error(round, error));
            }
            (state.started_ms, report.clone())
        };
        let result = self.write_pdca_memory(id, started, &report).await.map_err(|e| e.message);
        let reply = match &result {
            Ok(key) => format!("Round {round} saved to project Memory {key}."),
            Err(e) => memory_error(round, e),
        };
        let mut runs = self.swarms.runs.lock();
        let run = runs.get_mut(id).ok_or_else(|| IdeError::not_found("swarm removed while saving Memory"))?;
        let mut updated = run.swarm.clone();
        let state = updated
            .pdca
            .as_mut()
            .filter(|p| p.started_ms == started)
            .ok_or_else(|| IdeError::invalid("PDCA changed while saving Memory"))?;
        state.record_memory(round, result)?;
        self.swarms.write_state(&updated)?;
        run.swarm = updated;
        self.emit_swarm(&run.swarm);
        Ok(reply)
    }

    pub(super) async fn pdca_tool(&self, seat: &AgentTaskSwarm, task: &str, args: Value) -> IdeResult<String> {
        let id = seat.swarm_id.as_str();
        let retry = args["retryMemory"] == true;
        // Resolve cross-window handles outside the board lock. The roster and live
        // state are checked together below, without blocking on a task lock.
        let workers = if seat.is_coordinator() && !retry && args["phase"] != "plan" {
            let seats = {
                let runs = self.swarms.runs.lock();
                let run = runs.get(id).ok_or_else(|| IdeError::not_found("no such swarm"))?;
                run.swarm.workers().filter_map(|m| Some((m.task.clone()?, m.window.clone()))).collect::<Vec<_>>()
            };
            seats
                .into_iter()
                .filter_map(|(id, window)| {
                    let task = self.member_task_handle(&id, window.as_deref())?;
                    Some((id, task))
                })
                .collect::<HashMap<_, _>>()
        } else {
            HashMap::new()
        };
        let (round, reply) = {
            let mut runs = self.swarms.runs.lock();
            let run = runs.get_mut(id).ok_or_else(|| IdeError::not_found("no such swarm"))?;
            if !seat.is_coordinator()
                || run.swarm.coordinator != task
                || run.swarm.member(COORDINATOR).is_none_or(|m| m.removed || m.task.as_deref() != Some(task))
            {
                return Err(IdeError::invalid("only the active coordinator may advance PDCA"));
            }
            if retry {
                let round = args["round"]
                    .as_u64()
                    .and_then(|r| r.try_into().ok())
                    .ok_or_else(|| IdeError::invalid("provide the completed round number"))?;
                (round, String::new())
            } else {
                let step: PdcaStep = serde_json::from_value(args)
                    .map_err(|e| IdeError::invalid(format!("invalid PDCA arguments: {e}")))?;
                let mut updated = run.swarm.clone();
                let state = updated.pdca.as_mut().ok_or_else(|| IdeError::invalid("PDCA is not enabled"))?;
                if updated.state != SwarmState::Running || !state.active() || state.observe(crate::now_ms()) {
                    return Err(IdeError::invalid("PDCA is disabled, stopped or finished. Check swarm status."));
                }
                let phase = step.phase;
                let round = step.round;
                state.advance(step)?;
                if phase == Phase::Do {
                    run.check_pdca_execution(round)?;
                }
                if matches!(phase, Phase::Check | Phase::Act) {
                    run.check_finish()?;
                }
                if phase != Phase::Plan {
                    for member in run.swarm.workers() {
                        let Some(handle) = member.task.as_ref().and_then(|id| workers.get(id)) else {
                            return Err(IdeError::invalid(format!(
                                "Cannot verify {} is idle. Check status, reconnect or remove this member.",
                                member.name
                            )));
                        };
                        if handle.state.try_lock().is_none_or(|s| {
                            s.busy
                                || !s.background_tasks.is_empty()
                                || matches!(
                                    s.task.status,
                                    AgentStatus::Starting | AgentStatus::Running | AgentStatus::NeedsInput
                                )
                        }) {
                            return Err(IdeError::invalid(format!(
                                "{} is still working. Wait until all workers are idle, then retry this phase.",
                                member.name
                            )));
                        }
                    }
                }
                if state.phase == Phase::Finished {
                    updated.state = SwarmState::Done;
                }
                let mut reply = match state.phase {
                    Phase::Plan => format!("End this turn. Feedback will wake you for Plan round {}.", state.round),
                    Phase::Do => {
                        "Dispatch and track this round's work. Review and close it before submitting execution.".into()
                    }
                    Phase::Check => "Check the integrated result. Submit verification with phase check.".into(),
                    Phase::Act => "Submit improvement, conclusion and decision with phase act.".into(),
                    Phase::Finished => {
                        format!("Swarm finished ({}). Report the outcome to the user.", json!(state.exit_reason))
                    }
                };
                self.swarms.write_state(&updated)?;
                run.swarm = updated;
                self.emit_swarm(&run.swarm);
                self.swarms.kick.notify_one();
                if phase != Phase::Act {
                    return Ok(reply);
                }
                if let Err(e) = self.ensure_pdca_feedback(run) {
                    reply = format!(
                        "Act recorded. Could not post feedback ({e}). Read swarm status and continue with the next plan."
                    );
                }
                (round, reply)
            }
        };
        let memory = self.save_pdca_memory(id, round, retry).await?;
        Ok(format!("{reply} {memory}").trim().to_owned())
    }
}

fn memory_error(round: u32, error: &str) -> String {
    format!("Memory write failed: {error}. Retry swarm{{action:\"pdca\",round:{round},retryMemory:true}}.")
}

#[cfg(test)]
mod tests {
    use super::super::tests::{assignment_manager, board_call, idle_task, track};
    use super::*;

    fn limits() -> SwarmPdcaConfig {
        SwarmPdcaConfig { enabled: true, max_rounds: Some(3), max_tokens: Some(10_000_000), max_hours: Some(2) }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn limits_interrupt_partial_work_and_prevent_resume_or_reopening() {
        for by_time in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let manager = assignment_manager(tmp.path());
            let coord = |args| board_call(&manager, COORDINATOR, args);
            {
                let mut runs = manager.swarms.runs.lock();
                let run = runs.get_mut("test").unwrap();
                manager.update_swarm_options(run, None, Some(limits())).unwrap();
            }
            coord(json!({"action":"pdca","round":1,"phase":"plan","plan":"ship"})).await.unwrap();
            coord(track("api", "running")).await.unwrap();
            if by_time {
                manager.swarm_stop("test").unwrap();
            }
            {
                let mut runs = manager.swarms.runs.lock();
                let run = runs.get_mut("test").unwrap();
                let state = run.swarm.pdca.as_mut().unwrap();
                if by_time {
                    state.started_ms -= 7_200_000.0;
                    state.rounds[0].started_ms = state.started_ms;
                } else {
                    state.add_usage(1, 10_000_000, false);
                }
                manager.swarms.write_state(&run.swarm).unwrap();
            }
            if by_time {
                manager.swarm_resume("test").unwrap();
            } else {
                manager.swarm_tick().await;
            }
            assert!(coord(json!({"text":"@api reopen"})).await.is_err());
            assert!(coord(track("api", "running")).await.is_err());
            manager.swarm_stop("test").unwrap();
            manager.swarm_resume("test").unwrap();
            let restored = Swarms::load(manager.swarms.dir.clone());
            let run = restored.runs.lock().remove("test").unwrap();
            assert_eq!(run.swarm.state, SwarmState::Done);
            let state = run.swarm.enabled_pdca().unwrap();
            assert_eq!(state.phase, Phase::Finished);
            assert_eq!(json!(state.exit_reason), if by_time { "maxHours" } else { "maxTokens" });
            assert_eq!(state.rounds[0].plan, "ship");
            assert!(state.rounds[0].verification.is_empty());
            assert!(state.rounds[0].decision.is_none());
            assert!(run.check_finish().is_err(), "a limit never accepts or cancels a tracked item");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn existing_task_preserves_mode_history_and_rolls_back_failed_steps() {
        let tmp = tempfile::tempdir().unwrap();
        let manager = Arc::new(assignment_manager(tmp.path()));
        manager.start_swarms();
        let task = idle_task(&manager).await;
        let set = |mode, config| manager.set_task_swarm(&task, true, mode, config);
        let coord = |args| manager.swarm_tool(&task, "swarm", args);
        let invalid = SwarmPdcaConfig { enabled: true, ..Default::default() };
        assert!(set(None, Some(invalid.clone())).is_err());
        let id = set(Some(SwarmMode::Conductor), None).unwrap().swarm.unwrap().swarm_id;
        set(None, Some(limits())).unwrap();
        assert!(set(Some(SwarmMode::Blackboard), Some(invalid)).is_err());
        assert_eq!(manager.swarm(&id).unwrap().swarm.mode, SwarmMode::Conductor);
        let plan = json!({"action":"pdca","phase":"plan","round":1,"plan":"recover me"});
        let state_path = manager.swarms.folder(&id).join("state.json");
        std::fs::remove_file(&state_path).unwrap();
        std::fs::create_dir(&state_path).unwrap();
        assert!(coord(plan.clone()).await.is_err());
        assert_eq!(manager.swarm(&id).unwrap().swarm.pdca.unwrap().phase, Phase::Plan);
        std::fs::remove_dir(&state_path).unwrap();
        coord(plan).await.unwrap();
        // A placement started before PDCA was enabled cannot land in this Do.
        let coordinator = manager.task_snapshot(&task).unwrap();
        let member = parse_members(&json!({"members":[{"name":"api","brief":"test"}]})).unwrap().remove(0);
        let stale =
            manager.add_member(&id, None, &coordinator, &coordinator, None, &mut None, &member).await.unwrap_err();
        assert!(stale.message.contains("round changed"), "{stale}");
        assert_eq!(manager.swarm(&id).unwrap().swarm.head, 0);
        set(Some(SwarmMode::Blackboard), None).unwrap();
        manager.swarm_stop(&id).unwrap();
        assert!(coord(json!({"action":"pdca","phase":"do","round":1,"execution":"x"})).await.is_err());
        manager.swarm_resume(&id).unwrap();
        set(None, Some(SwarmPdcaConfig::default())).unwrap();
        assert!(manager.set_task_swarm(&task, false, None, None).is_err());
        assert!(!coord(json!({"action":"guide"})).await.unwrap().contains("PDCA is enabled"));
        set(None, Some(limits())).unwrap();
        let restored = Swarms::load(manager.swarms.dir.clone());
        let run = restored.runs.lock().remove(&id).unwrap();
        assert_eq!(run.swarm.mode, SwarmMode::Blackboard);
        assert_eq!(run.swarm.enabled_pdca().unwrap().phase, Phase::Do);
        assert_eq!(run.swarm.enabled_pdca().unwrap().rounds[0].plan, "recover me");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn workerless_swarm_can_be_disabled_until_a_report_or_limit_exists() {
        let tmp = tempfile::tempdir().unwrap();
        let manager = Arc::new(assignment_manager(tmp.path()));
        manager.start_swarms();
        let task = idle_task(&manager).await;
        let enable = || manager.set_task_swarm(&task, true, None, Some(limits())).unwrap().swarm.unwrap().swarm_id;
        let empty = enable();
        manager.set_task_swarm(&task, false, None, None).unwrap();
        assert!(!manager.has_swarm(&empty));
        let interrupted = enable();
        {
            let mut runs = manager.swarms.runs.lock();
            let run = runs.get_mut(&interrupted).unwrap();
            run.swarm.pdca.as_mut().unwrap().add_usage(1, 10_000_000, false);
        }
        assert!(manager.set_task_swarm(&task, false, None, None).is_err());
        let restored = Swarms::load(manager.swarms.dir.clone());
        let run = restored.runs.lock().remove(&interrupted).unwrap();
        assert_eq!(run.swarm.state, SwarmState::Done);
        assert_eq!(run.swarm.pdca.unwrap().rounds[0].exit_reason, Some(SwarmPdcaExit::MaxTokens));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn recover_act_after_restart_and_retry_memory_without_repeating_feedback() {
        let tmp = tempfile::tempdir().unwrap();
        let manager = assignment_manager(tmp.path());
        let mut state = SwarmPdcaState::new(limits(), crate::now_ms()).unwrap();
        for input in [
            json!({"phase":"plan","round":1,"plan":"first plan"}),
            json!({"phase":"do","round":1,"execution":"implemented"}),
            json!({"phase":"check","round":1,"verification":"passed"}),
            json!({"phase":"act","round":1,"decision":"continue","improvement":"test boundaries","conclusion":"improve coverage","feedback":"replan @all"}),
        ] {
            state.advance(serde_json::from_value(input).unwrap()).unwrap();
        }
        let mut snapshot = manager.swarm("test").unwrap().swarm;
        snapshot.pdca = Some(state);
        manager.swarms.write_state(&snapshot).unwrap();
        let restored = Swarms::load(manager.swarms.dir.clone());
        let run = restored.runs.lock().remove("test").unwrap();
        manager.swarms.runs.lock().insert("test".into(), run);
        // Force the session-only fallback. It cannot count as a successful shared write.
        let path = tmp.path().join(ide_store::MEMORY_DB);
        std::fs::create_dir(&path).unwrap();
        manager.swarm_tick().await;
        let result = manager.swarm("test").unwrap();
        assert_eq!(result.posts[0].mentions, [COORDINATOR]);
        let state = result.swarm.pdca.unwrap();
        assert!(state.rounds[0].memory_error.is_some());
        std::fs::remove_dir(path).unwrap();
        let retry = json!({"action":"pdca","round":1,"retryMemory":true});
        assert!(board_call(&manager, "api", retry.clone()).await.is_err());
        board_call(&manager, COORDINATOR, retry).await.unwrap();
        manager.swarm_tick().await;
        let restored = Swarms::load(manager.swarms.dir.clone());
        let run = restored.runs.lock().remove("test").unwrap();
        assert_eq!(run.posts.len(), 1);
        let state = run.swarm.pdca.unwrap();
        assert_eq!(state.round, 2);
        assert!(state.rounds[0].memory_error.is_none());
        let key = state.rounds[0].memory_id.as_deref().unwrap();
        let items = crate::memory::list_with_store(ide_store::memory_store(tmp.path()), tmp.path(), false);
        assert!(items.iter().any(|item| item.key == key && item.content.contains("test boundaries")));
    }
}
