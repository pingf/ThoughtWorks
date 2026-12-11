//! Host adapter bridging [`crate::Host`] into the standalone `ide-reverie` crate.

use crate::Host;
use ide_core::{IdeEvent, IdeResult};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub use ide_reverie::*;

impl ide_reverie::ReverieHost for Host {
    fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    fn runtime(&self) -> &tokio::runtime::Handle {
        &self.runtime
    }

    fn reverie(&self) -> &Arc<ReverieService> {
        &self.reverie
    }

    fn get_secret(&self, key: &str) -> Option<String> {
        self.agent_secrets.get(key)
    }

    fn set_secret(&self, key: &str, value: &str) -> IdeResult<()> {
        self.agent_secrets.set(key, value).map(|_| ())
    }

    fn delete_secret(&self, key: &str) {
        self.agent_secrets.delete(key);
    }

    fn gateway(&self) -> &Arc<ide_gateway::GatewayService> {
        &self.gateway
    }

    fn agent_dispatcher(&self) -> &Arc<ide_agent::AgentDispatcher> {
        &self.agent_dispatcher
    }

    fn wiki(&self) -> &ide_store::wiki::WikiRepo {
        Host::wiki(self)
    }

    fn agent_context(&self) -> &ide_store::agent_context::AgentContextRepo {
        Host::agent_context(self)
    }

    fn is_path_trusted(&self, path: &Path) -> bool {
        self.trust.trusted(path).unwrap_or(false)
    }

    fn open_projects(&self) -> Vec<ReverieOpenProject> {
        self.projects()
            .into_iter()
            .filter(|p| !p.light)
            .map(|p| {
                let window_labels = self.windows_for_root(&p.root);
                ReverieOpenProject {
                    root: p.root.clone(),
                    trusted: p.is_trusted(),
                    window_labels,
                }
            })
            .collect()
    }

    fn project_root_for_window(&self, window: &str) -> Option<PathBuf> {
        self.project(window).ok().filter(|p| !p.light).map(|p| p.root.clone())
    }

    fn notify_reverie_changed(&self) {
        Host::notify_reverie_changed(self);
    }

    fn notify_memory_changed(&self) {
        Host::notify_memory_changed(self);
    }

    fn notify_wiki_space_changed(&self, space: &str) {
        let event = IdeEvent::WikiChanged { space: space.to_owned() };
        for project in self.projects() {
            if space == "global" || (!project.light && crate::ops::wiki::project_space(&project) == space) {
                project.sink.emit(event.clone());
            }
        }
    }
}
