use super::*;

pub(super) fn configured(
    existing: Option<&SwarmPdcaState>,
    config: Option<SwarmPdcaConfig>,
) -> IdeResult<Option<SwarmPdcaState>> {
    let Some(config) = config else { return Ok(existing.cloned()) };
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
        Ok(Some(coordinator_guide(mode)))
    }
}
