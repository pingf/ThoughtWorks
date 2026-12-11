//! Coordination between `execute_run_configuration` (in `ide-host-mcp`) and the Run tool window
//! (`ops::run::run_start`).

use super::output::OutputCollector;
use crate::ops::Emit;
use ide_core::IdeResult;
use ide_run::{OutputChunk, RunConfig, RunInfo};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};

/// Run configuration parameter naming the `execute_run_configuration` call a start belongs to.
pub const CONFIG_RUN_PARAM: &str = "mcp.configRun";

struct ConfigLaunch {
    output: Arc<Mutex<OutputCollector>>,
    started: Option<Result<RunInfo, String>>,
}

static LAUNCHES: LazyLock<Mutex<HashMap<u64, ConfigLaunch>>> = LazyLock::new(Default::default);
static NEXT_LAUNCH: AtomicU64 = AtomicU64::new(1);

/// Registers a pending `execute_run_configuration` launch and returns its token.
pub fn register(output: Arc<Mutex<OutputCollector>>) -> u64 {
    let token = NEXT_LAUNCH.fetch_add(1, Ordering::Relaxed);
    LAUNCHES.lock().insert(token, ConfigLaunch { output, started: None });
    token
}

/// Removes the launch entry for `token`.
pub fn forget(token: u64) {
    LAUNCHES.lock().remove(&token);
}

/// Takes the start result recorded by [`ConfigRunLaunch::started`] for `token`.
pub fn take_started(token: u64) -> Option<Result<RunInfo, String>> {
    LAUNCHES.lock().get_mut(&token).and_then(|l| l.started.take())
}

/// The Run tool window's start of an `execute_run_configuration` run: its output also goes to
/// the call's output file, and the call learns the run it started.
pub struct ConfigRunLaunch {
    token: u64,
    output: Arc<Mutex<OutputCollector>>,
}

/// The call `config` was started for (its first start only; a rerun from the tab is the user's).
pub fn config_run_launch(config: &RunConfig) -> Option<ConfigRunLaunch> {
    let token = config.extras.params.get(CONFIG_RUN_PARAM)?.parse().ok()?;
    let launches = LAUNCHES.lock();
    let launch = launches.get(&token).filter(|l| l.started.is_none())?;
    Some(ConfigRunLaunch { token, output: launch.output.clone() })
}

impl ConfigRunLaunch {
    pub fn wrap_output(&self, on_output: Emit<OutputChunk>) -> Emit<OutputChunk> {
        let output = self.output.clone();
        Arc::new(move |chunk: OutputChunk| {
            // As JetBrains skips `ProcessOutputType.SYSTEM` (`Process finished…`).
            if let OutputChunk::Stdout { text } | OutputChunk::Stderr { text } = &chunk {
                output.lock().append(text);
            }
            on_output(chunk);
        })
    }

    pub fn started(&self, result: &IdeResult<RunInfo>) {
        if let Some(launch) = LAUNCHES.lock().get_mut(&self.token) {
            launch.started = Some(result.clone().map_err(|e| e.message));
        }
    }
}
