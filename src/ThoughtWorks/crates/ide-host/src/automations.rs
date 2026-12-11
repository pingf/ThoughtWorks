//! Host adapter wiring [`crate::Host`] into `ide_host_automations`.

pub use ide_host_automations::*;

use crate::Host;
use ide_agent::AgentManager;
use ide_core::settings::AgentAutomationSettings;
use ide_core::{IdeResult, SharedSink};
use ide_workspace::SettingsStore;
use std::path::{Path, PathBuf};
use std::sync::Arc;

impl AutomationHost for Host {
    fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    fn config_dir(&self) -> &Path {
        &self.config_dir
    }

    fn home_dir(&self) -> Option<PathBuf> {
        Host::home_dir(self)
    }

    fn runtime(&self) -> &tokio::runtime::Handle {
        &self.runtime
    }

    fn automation_settings(&self) -> AgentAutomationSettings {
        self.global_settings.effective().agents.automations
    }

    fn reload_automation_settings(&self) -> AgentAutomationSettings {
        self.global_settings.reload().agents.automations
    }

    fn reload_trust(&self) {
        let _ = self.trust.reload();
    }

    fn window_trusted(&self, root: &Path) -> Option<bool> {
        self.trust.window_trusted(root).ok()
    }

    fn require_trust(&self, window: &str) -> IdeResult<()> {
        Host::require_trust(self, window)
    }

    fn project_for_window(&self, window: &str) -> IdeResult<AutomationProject> {
        let p = self.project(window)?;
        Ok(AutomationProject {
            root: p.root.clone(),
            light: p.light,
            agents: p.agents.clone(),
            settings: p.settings.clone(),
            sink: p.sink.clone(),
        })
    }

    fn window_project(&self, root: &Path) -> Option<(String, AutomationProject)> {
        let (win, p) = Host::window_project(self, root)?;
        Some((
            win,
            AutomationProject {
                root: p.root.clone(),
                light: p.light,
                agents: p.agents.clone(),
                settings: p.settings.clone(),
                sink: p.sink.clone(),
            },
        ))
    }

    fn all_projects(&self) -> Vec<AutomationProject> {
        self.projects()
            .into_iter()
            .map(|p| AutomationProject {
                root: p.root.clone(),
                light: p.light,
                agents: p.agents.clone(),
                settings: p.settings.clone(),
                sink: p.sink.clone(),
            })
            .collect()
    }

    fn project_key(&self, root: &Path) -> String {
        crate::project::project_key(root)
    }

    fn sink_for(&self, window: &str) -> SharedSink {
        (self.sink_for)(window)
    }

    fn create_agent_manager(
        &self,
        root: &Path,
        project_key: &str,
        settings: &Arc<SettingsStore>,
        sink: &SharedSink,
        force_git_enabled: Option<bool>,
    ) -> Arc<AgentManager> {
        Host::create_agent_manager(self, root, project_key, settings, sink, force_git_enabled)
    }
}
