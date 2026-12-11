//! ThoughtWorks Plugin API 2.0 extensions (`thoughtworks:plugin@2.0.0`).
//!
//! These APIs layer on top of the OpenIDEA 1.x `plugin` world as a strict superset.
//! Plugins that do not call functions in this module remain pure OpenIDEA 1.x Wasm components;
//! plugins that call them target the ThoughtWorks 2.0 engine (`engines.thoughtworks = "^2.0"`).

use crate::{Error, NewTask};

/// Runtime identity of the ThoughtWorks plugin engine hosting this plugin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EngineInfo {
    /// The ThoughtWorks plugin engine version (e.g. `"2.0.0"`).
    pub engine_version: String,
    /// The upstream OpenIDEA plugin API version this host is a strict superset of (e.g. `"1.23.0"`).
    pub openidea_compat_version: String,
    /// Always `"thoughtworks"` on ThoughtWorks hosts.
    pub ecosystem: String,
}

#[cfg(target_arch = "wasm32")]
mod imp {
    use super::EngineInfo;
    use crate::thoughtworks_bindings::thoughtworks::plugin as tw_wit;
    use crate::{Error, NewTask};

    fn map_err(e: tw_wit::types::Error) -> Error {
        match e {
            tw_wit::types::Error::Denied(c) => Error::Denied(c),
            tw_wit::types::Error::Stale => Error::Stale,
            tw_wit::types::Error::NotFound(m) => Error::NotFound(m),
            tw_wit::types::Error::Invalid(m) => Error::Invalid(m),
            tw_wit::types::Error::Cancelled => Error::Cancelled,
            tw_wit::types::Error::Failed(m) => Error::Failed(m),
        }
    }

    pub fn engine_info() -> EngineInfo {
        let info = tw_wit::engine::info();
        EngineInfo {
            engine_version: info.engine_version,
            openidea_compat_version: info.openidea_compat_version,
            ecosystem: info.ecosystem,
        }
    }

    pub fn has_capability(capability: &str) -> bool {
        tw_wit::engine::has_capability(capability)
    }

    pub fn sidecar_call(id: &str, method: &str, params: &str) -> Result<String, Error> {
        tw_wit::sidecar::call(id, method, params).map_err(map_err)
    }

    pub fn fork_agent_session(agent: &str, session_id: &str, cwd: &str) -> Result<String, Error> {
        tw_wit::agents::fork_session(agent, session_id, cwd).map_err(map_err)
    }

    pub fn start_agent_task(task: &NewTask) -> Result<String, Error> {
        tw_wit::agents::start_task(&tw_wit::agents::NewTask {
            provider: task.provider.clone(),
            prompt: task.prompt.clone(),
            fork: task
                .fork
                .as_ref()
                .map(|f| tw_wit::agents::RecordedSession { session_id: f.session_id.clone(), cwd: f.cwd.clone() }),
        })
        .map_err(map_err)
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    use super::EngineInfo;
    use crate::mock::current;
    use crate::{Error, NewTask};

    pub fn engine_info() -> EngineInfo {
        current::thoughtworks_engine_info()
    }

    pub fn has_capability(capability: &str) -> bool {
        current::thoughtworks_has_capability(capability)
    }

    pub fn sidecar_call(id: &str, method: &str, params: &str) -> Result<String, Error> {
        current::sidecar_call(id, method, params)
    }

    pub fn fork_agent_session(agent: &str, session_id: &str, cwd: &str) -> Result<String, Error> {
        current::fork_agent_session(agent, session_id, cwd)
    }

    pub fn start_agent_task(task: &NewTask) -> Result<String, Error> {
        current::start_agent_task(task)
    }
}

/// Returns the ThoughtWorks plugin engine version and OpenIDEA compatibility level.
pub fn engine_info() -> EngineInfo {
    imp::engine_info()
}

/// Reports whether `capability` (e.g. `"agents"` or `"sidecar:agent"`) is granted to this plugin.
pub fn has_capability(capability: &str) -> bool {
    imp::has_capability(capability)
}

/// Calls a method on an approved native sidecar through the ThoughtWorks 2.0 interface.
pub fn sidecar_call(id: &str, method: &str, params: &str) -> Result<String, Error> {
    imp::sidecar_call(id, method, params)
}

/// Forks a recorded native agent session via the ThoughtWorks 2.0 interface.
pub fn fork_agent_session(agent: &str, session_id: &str, cwd: &str) -> Result<String, Error> {
    imp::fork_agent_session(agent, session_id, cwd)
}

/// Starts an unsent agent task in the invoking window via the ThoughtWorks 2.0 interface.
pub fn start_agent_task(task: &NewTask) -> Result<String, Error> {
    imp::start_agent_task(task)
}
