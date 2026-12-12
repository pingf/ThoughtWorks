//! Code plugins of remote projects:
//! Wasm runs where the project is, so `thoughtworks-server` hosts the desktop's
//! code plugins and they read, search, run processes and publish diagnostics
//! on the remote machine.
//!
//! The desktop stays the authority over what is installed and granted. It
//! pushes its live code plugins with [`SYNC_PACKAGES`]: first their digests
//! and grants, then the files of those the server doesn't have (one package
//! per request); a package missing from a sync is uninstalled. The server
//! installs them under `<data>/remote-plugins` and records the desktop's
//! grants (a `process:` grant is pinned to the program on this machine's
//! `PATH`).
//!
//! The commands a window needs at run time (`plugin_run_command`, `plugin_post_events`, …) are
//! `#[command]`s served by every project host, so a remote window's UI routes them here
//! unchanged. Plugin results come back as `plugin`
//! notifications ([`PluginEventMessage`]); secrets stay in the desktop's
//! keychain and are asked for with a `plugin_secret` request
//! ([`SecretRequest`]) when a request header needs one (rule 4).

use super::{PluginEvent, PluginHost, PluginSource};
use base64::Engine as _;
use ide_core::{IdeError, IdeResult};
use ide_extension::{MANIFEST_FILE, ledger};
use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// The server command the desktop calls with its packages.
pub const SYNC_PACKAGES: &str = "plugin_sync_packages";
/// Server → client notification carrying a [`PluginEventMessage`].
pub const EVENT_NOTIFICATION: &str = "plugin";
/// Server → client request ([`SecretRequest`] → `Option<String>`).
pub const SECRET_REQUEST: &str = "plugin_secret";
/// Mutations of declared secrets, kept on the desktop.
pub const SECRET_WRITE: &str = "plugin_secret_write";
/// OAuth listeners bound on the desktop, never the project server.
pub const AUTH_REQUEST: &str = "plugin_auth";

#[derive(Clone, Serialize, Deserialize)]
pub struct SecretWrite {
    pub plugin: String,
    pub name: String,
    pub value: Option<String>,
}

/// A remote plugin's operation on a desktop OAuth listener.
#[derive(Clone, Serialize, Deserialize)]
pub struct AuthRequest {
    pub plugin: String,
    pub operation: AuthOperation,
}
#[derive(Clone, Serialize, Deserialize)]
pub enum AuthOperation {
    Begin {
        path: String,
        #[serde(default)]
        port: u16,
    },
    Wait {
        id: u64,
        timeout_ms: u32,
    },
    Close {
        id: u64,
    },
    Clear,
}

/// Under the server's data directory.
pub const PLUGINS_DIR: &str = "remote-plugins";
pub const INCOMING_DIR: &str = "remote-plugins.incoming";
pub const SECRET_TIMEOUT: Duration = Duration::from_secs(10);
/// The longest a server may hold a desktop OAuth listener open in one request; a disconnect
/// abandons it earlier ([`PluginHost::forget_remote_loopbacks`]).
pub const REMOTE_AUTH_WAIT_MAX: Duration = Duration::from_secs(10 * 60);
pub const EVENT_FLUSH: Duration = Duration::from_millis(250);
pub const TICKS_PER_SUPERVISION: u32 = 20;

/// One live code plugin of the desktop.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemotePackage {
    pub id: String,
    /// [`package_digest`] of the package.
    pub digest: String,
    /// Capabilities the user granted on the desktop.
    pub granted: Vec<String>,
    /// Disabled packages remain installed so their persistent project data survives.
    #[serde(default = "enabled_by_default")]
    pub enabled: bool,
}

fn enabled_by_default() -> bool {
    true
}

/// One file of a package (`path` relative to the package, `data` base64).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PackageFile {
    pub path: String,
    pub data: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackageSyncReport {
    /// Packages the server needs the files of (send them in another sync).
    pub missing: Vec<String>,
    pub installed: Vec<String>,
    pub removed: Vec<String>,
    /// `id: reason`.
    pub failed: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PluginEventMessage {
    /// The window that invoked the plugin (`None`: every window of the connection).
    pub window: Option<String>,
    pub event: PluginEvent,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SecretRequest {
    pub plugin: String,
    pub name: String,
}

/// Identifies a package's content: the manifest, the files its declarations
/// reference and the component.
pub fn package_digest(dir: &Path, files: &[PathBuf]) -> IdeResult<String> {
    let mut all = files.to_vec();
    all.push(PathBuf::from(MANIFEST_FILE));
    Ok(ledger::package_hash(dir, &all)?)
}

/// Whether a plugin event means something to a remote window (the desktop
/// owns the plugin list, themes and consent). The desktop checks it again on
/// arrival: a server may send anything, and only what acts on the remote project
/// passes. A command may only be another plugin command, which runs on the server.
pub fn forwarded(event: &PluginEvent) -> bool {
    if let PluginEvent::ExecuteCommand { id, .. } = event {
        return plugin_command(id);
    }
    matches!(
        event,
        PluginEvent::RunTargetsChanged
            | PluginEvent::WindowRequest { .. }
            | PluginEvent::ContentTabReply { .. }
            | PluginEvent::OpenDiff { .. }
            | PluginEvent::DecorationsChanged { .. }
            | PluginEvent::ConsoleRulesChanged { .. }
            | PluginEvent::EditorOpen { .. }
            | PluginEvent::EditorRanges { .. }
            | PluginEvent::Notification { .. }
            | PluginEvent::StatusItemChanged { .. }
            | PluginEvent::WindowStatusItemChanged { .. }
            | PluginEvent::OutputChanged { .. }
            | PluginEvent::RevealOutput { .. }
            | PluginEvent::ContextChanged { .. }
            | PluginEvent::TaskStarted { .. }
            | PluginEvent::TaskProgress { .. }
            | PluginEvent::TaskEnded { .. }
            | PluginEvent::SubscriptionsChanged
            | PluginEvent::WebsocketReady { .. }
            | PluginEvent::ViewChanged { .. }
            | PluginEvent::ProjectViewRefresh { .. }
            | PluginEvent::ProjectViewSelect { .. }
            | PluginEvent::ViewMessage { .. }
            | PluginEvent::OpenTerminal { .. }
            | PluginEvent::OpenLocation { .. }
            | PluginEvent::OpenLogTab { .. }
            | PluginEvent::OpenWebTab { .. }
            | PluginEvent::UpdateWebTab { .. }
            | PluginEvent::CloseWebTab { .. }
            | PluginEvent::WebTabMessage { .. }
            | PluginEvent::CopyToClipboard { .. }
            | PluginEvent::OpenUrl { .. }
            | PluginEvent::PromptRequested { .. }
            | PluginEvent::PromptClosed { .. }
            | PluginEvent::PromptWaiting { .. }
            | PluginEvent::RevealView { .. }
            | PluginEvent::ViewBadgeChanged { .. }
            | PluginEvent::OpenSettings { .. }
            | PluginEvent::CommitRequested { .. }
            | PluginEvent::ClipboardRequested { .. }
            | PluginEvent::EndpointsChanged { .. }
    )
}

/// `plugin.<plugin id>.<command id>`, as the workbench names plugin commands.
fn plugin_command(id: &str) -> bool {
    id.strip_prefix("plugin.")
        .and_then(|rest| rest.split_once('.'))
        .is_some_and(|(plugin, command)| !plugin.is_empty() && !command.is_empty() && !command.ends_with('.'))
}

// ---- desktop side -----------------------------------------------------------

/// Whether a plugin is one the desktop sends to remote servers.
fn synced(plugin: &super::LoadedPlugin) -> bool {
    plugin.dev_root.is_none() && !plugin.invalid && plugin.manifest().wasm.is_some()
}

impl PluginHost {
    fn package_files(&self, plugin: &super::LoadedPlugin) -> IdeResult<Vec<PathBuf>> {
        let set = self.prepare(&plugin.pkg).map_err(IdeError::invalid)?;
        Ok(set.files.into_iter().chain(plugin.manifest().wasm.clone()).collect())
    }

    /// The live code plugins (installed or linked) for a remote project's server.
    pub fn remote_packages(&self) -> Vec<RemotePackage> {
        let plugins: Vec<_> = self.plugins.read().values().cloned().collect();
        plugins
            .iter()
            .filter(|p| synced(p))
            .filter_map(|p| {
                let files = self.package_files(p).ok()?;
                let digest = package_digest(p.dir(), &files).ok()?;
                let granted = p.meta.lock().granted.iter().map(ToString::to_string).collect();
                Some(RemotePackage {
                    id: p.id().to_owned(),
                    digest,
                    granted,
                    enabled: matches!(p.status(), super::PluginStatus::Active | super::PluginStatus::Inactive),
                })
            })
            .collect()
    }

    /// The files of a package for [`SYNC_PACKAGES`], the manifest first.
    pub fn remote_package_files(&self, id: &str) -> IdeResult<Vec<PackageFile>> {
        let plugin = self.get(id)?;
        let files = self.package_files(&plugin)?;
        std::iter::once(PathBuf::from(MANIFEST_FILE))
            .chain(files)
            .map(|rel| {
                let bytes = std::fs::read(plugin.dir().join(&rel))?;
                let path = rel.to_str().ok_or_else(|| IdeError::invalid("non UTF-8 file name"))?.replace('\\', "/");
                Ok(PackageFile { path, data: base64::engine::general_purpose::STANDARD.encode(bytes) })
            })
            .collect()
    }

    /// A plugin a server may act for: one [`remote_packages`](Self::remote_packages) sends, and
    /// enabled. A server may name any plugin, so this is checked on every request it makes.
    fn remote_plugin(&self, id: &str) -> Result<Arc<super::LoadedPlugin>, String> {
        let plugin = self.get(id).map_err(|e| e.message)?;
        if !synced(&plugin) || !matches!(plugin.status(), super::PluginStatus::Active | super::PluginStatus::Inactive) {
            return Err("plugin not available remotely".into());
        }
        Ok(plugin)
    }

    /// A secret a plugin declares, for its remote instance (`plugin_secret`): only with a current
    /// `secrets` grant, as a request header on this machine needs.
    pub fn declared_secret(&self, id: &str, name: &str) -> Option<String> {
        let plugin = self.remote_plugin(id).ok()?;
        if !plugin.meta.lock().granted.iter().any(|g| g.covers(&ide_extension::Capability::Secrets)) {
            return None;
        }
        if !self.ui.items(super::providers::SECRETS_POINT, Some(plugin.id())).iter().any(|s| s.key == name) {
            return None;
        }
        let store = self.shared.secrets.read().clone();
        store.get(plugin.id(), name)
    }

    /// Replaces the loopback OAuth service (used by `RemotePlugins` on remote servers).
    pub fn set_loopbacks_service(&self, service: Arc<dyn super::auth::Service>) {
        *self.shared.loopbacks.write() = service;
    }

    /// Ids of currently installed (non-dev, non-linked) plugins.
    pub fn installed_plugin_ids(&self) -> Vec<String> {
        self.plugins
            .read()
            .values()
            .filter(|p| p.source == PluginSource::Installed)
            .map(|p| p.id().to_owned())
            .collect()
    }

    /// Current content digest of an installed valid plugin, if present.
    pub fn installed_package_digest(&self, id: &str) -> Option<String> {
        let plugin = self.plugins.read().get(id).cloned()?;
        if plugin.source != PluginSource::Installed || plugin.invalid {
            return None;
        }
        let files = self.package_files(&plugin).ok()?;
        package_digest(plugin.dir(), &files).ok()
    }
}

pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && !id.starts_with('.')
        && id.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

/// `path` as a relative path inside a package (no `..`, no root).
pub fn safe_relative(path: &str) -> IdeResult<PathBuf> {
    let p = Path::new(path);
    if path.is_empty() || !p.components().all(|c| matches!(c, Component::Normal(_))) {
        return Err(IdeError::invalid(format!("invalid file path {path:?} in package")));
    }
    Ok(p.to_path_buf())
}

impl PluginHost {
    /// A remote instance may mutate only declared secrets with a current grant.
    pub fn remote_secret_write(&self, request: SecretWrite) -> Result<(), String> {
        let plugin = self.remote_plugin(&request.plugin)?;
        if !plugin.meta.lock().granted.iter().any(|g| g.covers(&ide_extension::Capability::Secrets)) {
            return Err("secrets capability not granted".into());
        }
        if !self.ui.items(super::providers::SECRETS_POINT, Some(plugin.id())).iter().any(|s| s.key == request.name) {
            return Err("undeclared secret".into());
        }
        if request.value.as_ref().is_some_and(|v| v.len() > 64 << 10) {
            return Err("secret value too long".into());
        }
        self.shared.secrets.read().set(plugin.id(), &request.name, request.value.as_deref())
    }
    /// Serves a connected remote instance using this connection's actual window.
    pub fn remote_auth(&self, window: &str, request: AuthRequest) -> Result<serde_json::Value, ide_plugin::HostError> {
        if matches!(&request.operation, AuthOperation::Begin { .. } | AuthOperation::Wait { .. }) {
            self.remote_plugin(&request.plugin).map_err(ide_plugin::HostError::NotFound)?;
        }
        let owner = format!("remote:{window}:{}", request.plugin);
        let service = self.shared.loopbacks.read().clone();
        let result = match request.operation {
            AuthOperation::Begin { path, port } => {
                if self.shared.client_closed(window) {
                    return Err(ide_plugin::HostError::Cancelled);
                }
                serde_json::to_value(service.begin_on(&owner, window, &path, port)?)
            }
            AuthOperation::Wait { id, timeout_ms } => serde_json::to_value(service.wait(
                &owner,
                id,
                Duration::from_millis(u64::from(timeout_ms)).min(REMOTE_AUTH_WAIT_MAX),
                &ide_core::CancellationToken::new(),
            )?),
            AuthOperation::Close { id } => {
                service.close(&owner, id);
                Ok(serde_json::Value::Null)
            }
            AuthOperation::Clear => {
                service.clear(&owner);
                Ok(serde_json::Value::Null)
            }
        };
        result.map_err(|e| ide_plugin::HostError::Failed(e.to_string()))
    }
    /// A remote transport closed; abandon its browser listeners.
    pub fn forget_remote_loopbacks(&self, window: &str) {
        self.shared.loopbacks.read().forget_window(window);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_paths_stay_inside_the_package() {
        assert!(safe_relative("dist/plugin.wasm").is_ok());
        for bad in ["", "../x", "/etc/passwd", "a/../../b", "./x"] {
            assert!(safe_relative(bad).is_err(), "{bad}");
        }
        assert!(valid_id("ai-completion"));
        assert!(!valid_id("../x") && !valid_id(".data") && !valid_id(""));
    }

    fn execute(id: &str) -> PluginEvent {
        PluginEvent::ExecuteCommand {
            request_id: "1".into(),
            id: id.into(),
            arg: Some(r"\\host.example\share\pkg".into()),
            chain: vec!["tools".into()],
        }
    }

    #[test]
    fn a_server_runs_only_plugin_commands_in_the_desktop_window() {
        assert!(forwarded(&execute("plugin.tools.build")));
        assert!(forwarded(&execute("plugin.acme.tools.build.all")));
        for id in [
            "plugins.installFromDisk",
            "project.revokeTrust",
            "project.removeTrustedLocation",
            "ssh.startSession",
            "file.openProjectPath",
            "terminal.runCommand",
            "plugin.",
            "plugin.tools",
            "plugin..build",
            "plugin.tools.",
        ] {
            assert!(!forwarded(&execute(id)), "{id}");
        }
    }

    #[test]
    fn a_server_does_not_open_desktop_folders() {
        let open = PluginEvent::OpenProject {
            plugin_id: "tools".into(),
            path: r"\\host.example\share\project".into(),
            new_window: true,
        };
        assert!(!forwarded(&open));
    }
}
