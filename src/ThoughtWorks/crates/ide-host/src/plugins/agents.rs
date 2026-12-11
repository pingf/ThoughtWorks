//! The `agents` extension point: declarative external ACP coding agents inside a
//! plugin package (`[[contributes.agents]]`), exposed to [`ide_agent::AgentManager`]
//! via [`ide_agent::PluginAgentSpec`].
//!
//! ```toml
//! [[contributes.agents]]
//! id = "nova"
//! name = "Nova"
//! command = "bin/nova-acp"
//! args = []
//! loginHint = "Set NOVA_TOKEN in Settings › Agents › Nova."
//! ```
//!
//! Relative `command` paths containing a path separator (e.g. `bin/nova-acp`) are
//! resolved safely inside the plugin's install directory; bare executable names are
//! kept for `PATH` lookup.

use super::PluginHost;
use ide_agent::PluginAgentSpec;
use ide_extension::{Disposable, ExtensionPoint, Package, Placement, Prepared, decode, validate_item_id};
use parking_lot::RwLock;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

pub const POINT_ID: &str = "agents";

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Decl {
    id: String,
    name: String,
    #[serde(default)]
    driver: Option<String>,
    command: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    login_hint: String,
}

#[derive(Clone, Debug)]
struct ContributedAgent {
    spec: PluginAgentSpec,
}

/// Contributed external ACP agents of loaded plugins.
#[derive(Default)]
pub struct PluginAgents {
    items: RwLock<Vec<(u64, ContributedAgent)>>,
    seq: AtomicU64,
    revision: AtomicU64,
}

impl PluginAgents {
    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    fn add(self: &Arc<Self>, item: ContributedAgent) -> Disposable {
        let seq = self.seq.fetch_add(1, Ordering::AcqRel);
        self.items.write().push((seq, item));
        self.revision.fetch_add(1, Ordering::AcqRel);
        let weak = Arc::downgrade(self);
        Disposable::new(move || {
            if let Some(this) = weak.upgrade() {
                this.items.write().retain(|(s, _)| *s != seq);
                this.revision.fetch_add(1, Ordering::AcqRel);
            }
        })
    }

    pub fn list(&self) -> Vec<PluginAgentSpec> {
        self.items.read().iter().map(|(_, item)| item.spec.clone()).collect()
    }
}

pub struct AgentsPoint {
    store: Arc<PluginAgents>,
}

impl AgentsPoint {
    pub fn new(store: Arc<PluginAgents>) -> Self {
        Self { store }
    }
}

fn resolve_command(pkg_dir: &Path, raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("agent command must not be empty".into());
    }
    let path = Path::new(trimmed);
    if path.is_absolute() {
        return Ok(trimmed.to_owned());
    }
    // Bare executable name (e.g. `nova-acp`) is resolved via PATH.
    if path.components().count() == 1 && !trimmed.contains('/') && !trimmed.contains('\\') {
        return Ok(trimmed.to_owned());
    }
    // Package-relative binary (e.g. `bin/nova-acp`): must stay inside the plugin directory.
    let mut clean = PathBuf::new();
    for c in path.components() {
        match c {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            _ => return Err(format!("agent command {:?} escapes the plugin directory", trimmed)),
        }
    }
    if clean.as_os_str().is_empty() {
        return Err("agent command must not be empty".into());
    }
    Ok(pkg_dir.join(clean).to_string_lossy().into_owned())
}

impl ExtensionPoint for AgentsPoint {
    fn id(&self) -> &'static str {
        POINT_ID
    }

    fn placement(&self) -> Placement {
        Placement::Workspace
    }

    fn prepare(&self, pkg: &Package, decl: toml::Value) -> Result<Prepared, String> {
        let d: Decl = decode(POINT_ID, decl)?;
        validate_item_id(&d.id, "agent id")?;
        if d.name.trim().is_empty() {
            return Err(format!("agent {:?} has an empty name", d.id));
        }
        if let Some(ref driver) = d.driver
            && !matches!(driver.as_str(), "acp" | "nova")
        {
            return Err(format!("agent {:?} has unsupported driver {:?} (expected `acp` or `nova`)", d.id, driver));
        }
        let command = resolve_command(&pkg.dir, &d.command)?;
        let item = ContributedAgent {
            spec: PluginAgentSpec {
                id: d.id,
                name: d.name.trim().to_owned(),
                driver: d.driver,
                command,
                args: d.args,
                env: d.env.into_iter().collect(),
                login_hint: d.login_hint,
            },
        };
        let label = format!("agent:{}", item.spec.id);
        let store = self.store.clone();
        Ok(Prepared::new(label, move || Ok(store.add(item))))
    }
}

impl PluginHost {
    /// External ACP agents contributed by currently loaded & enabled plugins.
    pub fn plugin_agents(&self) -> Vec<PluginAgentSpec> {
        let _ = &self.agents;
        self.agents.list()
    }
}
