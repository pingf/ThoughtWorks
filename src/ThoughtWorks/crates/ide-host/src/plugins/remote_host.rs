//! Remote project server plugin host (`RemotePlugins`), backed by `ide-host-plugins`.

pub use ide_host_plugins::remote_host::*;

use super::{Consent, HostWorkspace, PluginEvent, PluginHost, SecretStore};
use crate::catalogue::TrustClass;
use crate::ops::blocking;
use crate::rpc::{Dispatcher, PeerHandle};
use base64::Engine as _;
use ide_core::{IdeError, IdeResult};
use ide_host_plugins::ide_extension::MANIFEST_FILE;
use ide_host_plugins::ide_plugin::Limits;
use parking_lot::Mutex;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The plugin host of `thoughtworks-server`.
pub struct RemotePlugins {
    host: Arc<PluginHost>,
    incoming: PathBuf,
    sync: Mutex<()>,
}

/// Secrets from the desktop's keychain, asked for when used.
struct ClientSecrets {
    peer: Arc<dyn PeerHandle>,
    runtime: tokio::runtime::Handle,
}

impl SecretStore for ClientSecrets {
    fn get(&self, plugin: &str, name: &str) -> Option<String> {
        let peer = self.peer.current()?;
        let request = SecretRequest { plugin: plugin.to_owned(), name: name.to_owned() };
        let ask = async move {
            tokio::time::timeout(SECRET_TIMEOUT, peer.request::<_, Option<String>>(SECRET_REQUEST, request, None)).await
        };
        // Plugin threads block on the runtime; a runtime worker (a host
        // command asking) must leave its thread to the other tasks first.
        let answer = if tokio::runtime::Handle::try_current().is_ok() {
            tokio::task::block_in_place(|| self.runtime.block_on(ask))
        } else {
            self.runtime.block_on(ask)
        };
        match answer {
            Ok(Ok(value)) => value,
            Ok(Err(e)) => {
                tracing::warn!("plugin secret {plugin}/{name}: {e}");
                None
            }
            Err(_) => None,
        }
    }

    fn set(&self, plugin: &str, name: &str, value: Option<&str>) -> Result<(), String> {
        let peer = self.peer.current().ok_or("desktop disconnected")?;
        let request = SecretWrite { plugin: plugin.into(), name: name.into(), value: value.map(str::to_owned) };
        let ask = async {
            tokio::time::timeout(SECRET_TIMEOUT, peer.request::<_, Result<(), String>>(SECRET_WRITE, request, None))
                .await
        };
        let answer = if tokio::runtime::Handle::try_current().is_ok() {
            tokio::task::block_in_place(|| self.runtime.block_on(ask))
        } else {
            self.runtime.block_on(ask)
        };
        answer.map_err(|_| "desktop timed out".to_owned())?.map_err(|e| e.to_string())?
    }
}

impl RemotePlugins {
    /// Creates the host over `<data_dir>/remote-plugins`, loads what earlier
    /// sessions installed and starts event delivery and supervision.
    pub fn start<P: PeerHandle>(data_dir: &Path, projects: &Arc<crate::Host>, peer: Arc<P>) -> IdeResult<Arc<Self>> {
        let peer: Arc<dyn PeerHandle> = peer;
        let sink_peer = peer.clone();
        let sink = move |client: Option<&str>, event: PluginEvent| {
            if forwarded(&event)
                && let Some(p) = sink_peer.current()
            {
                let _ = p.notify(EVENT_NOTIFICATION, PluginEventMessage { window: client.map(str::to_owned), event });
            }
        };
        let host = Arc::new(PluginHost::new(data_dir.join(PLUGINS_DIR), Arc::new(sink), Limits::default())?);
        host.set_net_hosts_session_only();
        projects.set_plugin_host(&host);
        host.set_workspace(Some(Arc::new(HostWorkspace(Arc::downgrade(projects)))));
        host.set_secret_store(Arc::new(ClientSecrets { peer: peer.clone(), runtime: projects.runtime.clone() }));
        host.set_loopbacks_service(Arc::new(ClientLoopbacks { peer, runtime: projects.runtime.clone() }));
        let trust = Arc::downgrade(projects);
        host.set_project_policy(Arc::new(move |root| {
            trust.upgrade().is_some_and(|h| h.trust.trusted(root).unwrap_or(false))
        }));
        super::set_editor_providers(Some(&host));
        ide_language::set_external_syntax(Some(host.syntax_provider()));
        ide_run::set_external_detection(Some(host.run_detection()));
        host.load_all();
        host.startup_finished();
        spawn_supervision(&host)?;
        Ok(Arc::new(Self { host, incoming: data_dir.join(INCOMING_DIR), sync: Mutex::new(()) }))
    }

    pub fn host(&self) -> &Arc<PluginHost> {
        &self.host
    }

    /// Makes the installed packages match `packages`: uninstalls the others,
    /// follows changed grants, installs those with `files` and reports the
    /// rest as missing.
    pub fn sync(
        &self,
        packages: Vec<RemotePackage>,
        mut files: BTreeMap<String, Vec<PackageFile>>,
    ) -> PackageSyncReport {
        let _guard = self.sync.lock();
        let mut report = PackageSyncReport::default();
        let wanted: BTreeSet<&str> = packages.iter().map(|p| p.id.as_str()).collect();
        let installed = self.host.installed_plugin_ids();
        for id in installed.iter().filter(|id| !wanted.contains(id.as_str())) {
            match self.host.uninstall(id) {
                Ok(()) => report.removed.push(id.clone()),
                Err(e) => report.failed.push(format!("{id}: {e}")),
            }
        }
        for pkg in packages {
            if !valid_id(&pkg.id) {
                report.failed.push(format!("{}: invalid plugin id", pkg.id));
                continue;
            }
            if !pkg.enabled {
                if self.host.info_of(&pkg.id).is_ok()
                    && let Err(e) = self.host.set_enabled(&pkg.id, false)
                {
                    report.failed.push(format!("{}: {e}", pkg.id));
                }
                continue;
            }
            // The desktop asked the user, change of signer included.
            let consent = Consent { optional: pkg.granted.clone(), signer_change: true };
            if self.host.installed_package_digest(&pkg.id).as_deref() == Some(pkg.digest.as_str()) {
                if let Err(e) = self.follow_grants(&pkg, &consent) {
                    report.failed.push(format!("{}: {e}", pkg.id));
                }
                continue;
            }
            match files.remove(&pkg.id) {
                None => report.missing.push(pkg.id),
                Some(list) => match self.install(&pkg, list, &consent) {
                    Ok(()) => report.installed.push(pkg.id),
                    Err(e) => report.failed.push(format!("{}: {}", pkg.id, e.message)),
                },
            }
        }
        report
    }

    fn follow_grants(&self, pkg: &RemotePackage, consent: &Consent) -> IdeResult<()> {
        let info = self.host.info_of(&pkg.id)?;
        let have: BTreeSet<&str> = info.capabilities.iter().filter(|c| c.granted).map(|c| c.id.as_str()).collect();
        let want: BTreeSet<&str> = pkg.granted.iter().map(String::as_str).collect();
        if have != want || info.status == super::PluginStatus::NeedsConsent {
            self.host.grant(&pkg.id, consent)?;
        }
        if info.status == super::PluginStatus::Disabled {
            self.host.set_enabled(&pkg.id, true)?;
        }
        Ok(())
    }

    fn install(&self, pkg: &RemotePackage, files: Vec<PackageFile>, consent: &Consent) -> IdeResult<()> {
        let dir = self.incoming.join(&pkg.id);
        let _ = std::fs::remove_dir_all(&dir);
        let result = (|| {
            let mut rels = Vec::new();
            for f in files {
                let rel = safe_relative(&f.path)?;
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(f.data.as_bytes())
                    .map_err(|e| IdeError::invalid(format!("{}: {e}", f.path)))?;
                let to = dir.join(&rel);
                if let Some(parent) = to.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&to, bytes)?;
                if rel != Path::new(MANIFEST_FILE) {
                    rels.push(rel);
                }
            }
            if package_digest(&dir, &rels)? != pkg.digest {
                return Err(IdeError::invalid("the package arrived incomplete or changed"));
            }
            let info = self.host.install_from_dir(&dir, consent)?;
            if info.id != pkg.id {
                let _ = self.host.uninstall(&info.id);
                return Err(IdeError::invalid(format!("the package is plugin {:?}", info.id)));
            }
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(&dir);
        result
    }

    /// [`SYNC_PACKAGES`]; the plugin commands of remote windows are `#[command]`s.
    pub fn register(self: &Arc<Self>, d: &mut Dispatcher) {
        let this = self.clone();
        d.add(SYNC_PACKAGES, TrustClass::Trusted, move |c| {
            let this = this.clone();
            async move {
                let packages: Vec<RemotePackage> = c.arg("packages")?;
                let files: Option<BTreeMap<String, Vec<PackageFile>>> = c.arg("files")?;
                blocking(move || Ok(this.sync(packages, files.unwrap_or_default()))).await
            }
        });
    }
}

fn spawn_supervision(host: &Arc<PluginHost>) -> IdeResult<()> {
    let wake = host.event_wake();
    let host = Arc::downgrade(host);
    std::thread::Builder::new().name("remote-plugins".into()).spawn(move || {
        let mut tick_due = Instant::now() + EVENT_FLUSH * TICKS_PER_SUPERVISION;
        loop {
            wake.wait(EVENT_FLUSH);
            let Some(host) = host.upgrade() else { return };
            host.flush_events();
            if Instant::now() >= tick_due {
                tick_due = Instant::now() + EVENT_FLUSH * TICKS_PER_SUPERVISION;
                host.tick();
            }
        }
    })?;
    Ok(())
}

struct ClientLoopbacks {
    peer: Arc<dyn PeerHandle>,
    runtime: tokio::runtime::Handle,
}

impl ClientLoopbacks {
    fn request(
        &self,
        plugin: &str,
        operation: AuthOperation,
        cancel: Option<ide_core::CancellationToken>,
    ) -> Result<serde_json::Value, ide_host_plugins::ide_plugin::HostError> {
        let peer = self.peer.current().ok_or(ide_host_plugins::ide_plugin::HostError::Cancelled)?;
        let timeout = match &operation {
            AuthOperation::Wait { timeout_ms, .. } => Duration::from_millis(u64::from(*timeout_ms)) + SECRET_TIMEOUT,
            _ => SECRET_TIMEOUT,
        };
        let request = AuthRequest { plugin: plugin.into(), operation };
        let ask = async {
            tokio::time::timeout(
                timeout,
                peer.request::<_, Result<serde_json::Value, ide_host_plugins::ide_plugin::HostError>>(
                    AUTH_REQUEST,
                    request,
                    cancel,
                ),
            )
            .await
            .map_err(|_| ide_host_plugins::ide_plugin::HostError::Failed("desktop OAuth request timed out".into()))?
            .map_err(|e| ide_host_plugins::ide_plugin::HostError::Failed(e.to_string()))?
        };
        if tokio::runtime::Handle::try_current().is_ok() {
            tokio::task::block_in_place(|| self.runtime.block_on(ask))
        } else {
            self.runtime.block_on(ask)
        }
    }
}

impl super::auth::Service for ClientLoopbacks {
    fn begin_on(
        &self,
        plugin: &str,
        _window: &str,
        path: &str,
        port: u16,
    ) -> Result<(u64, String), ide_host_plugins::ide_plugin::HostError> {
        let (id, uri): (u64, String) =
            serde_json::from_value(self.request(plugin, AuthOperation::Begin { path: path.into(), port }, None)?)
                .map_err(|e| ide_host_plugins::ide_plugin::HostError::Failed(e.to_string()))?;
        if port != 0 && !uri.contains(&format!(":{port}/")) {
            self.close(plugin, id);
            return Err(ide_host_plugins::ide_plugin::HostError::Failed(format!(
                "desktop ThoughtWorks does not support fixed OAuth loopback port {port}; update desktop ThoughtWorks"
            )));
        }
        Ok((id, uri))
    }
    fn wait(
        &self,
        plugin: &str,
        id: u64,
        timeout: Duration,
        cancel: &ide_core::CancellationToken,
    ) -> Result<Option<String>, ide_host_plugins::ide_plugin::HostError> {
        let result = self.request(
            plugin,
            AuthOperation::Wait { id, timeout_ms: timeout.as_millis().min(u128::from(u32::MAX)) as u32 },
            Some(cancel.clone()),
        );
        if cancel.is_cancelled() {
            self.close(plugin, id);
            return Err(ide_host_plugins::ide_plugin::HostError::Cancelled);
        }
        serde_json::from_value(result?).map_err(|e| ide_host_plugins::ide_plugin::HostError::Failed(e.to_string()))
    }
    fn close(&self, plugin: &str, id: u64) {
        let _ = self.request(plugin, AuthOperation::Close { id }, None);
    }
    fn clear(&self, plugin: &str) {
        let _ = self.request(plugin, AuthOperation::Clear, None);
    }
    fn forget_window(&self, _: &str) {}
}
