//! Native plugin sidecars. The registry contains only enabled, granted sidecars;
//! a window takes a process and media slots on demand.
mod media;
pub(crate) use media::Receiver as MediaReceiver;
mod peer;

use super::{LoadedPlugin, PluginHost, PluginSource};
use ide_core::error::ErrorKind;
use ide_core::{CancellationToken, IdeError, IdeResult};
use ide_extension::{Capability, Package, SIDECAR_TARGET};
use media::{Media, Receiver};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::Mutex as AsyncMutex;

const PINS_FILE: &str = ".sidecar-digests.json";
pub(super) type Pins = BTreeMap<PathBuf, String>;
type Programs = HashMap<String, Arc<Program>>;

pub(crate) fn has_packages(dir: &Path) -> bool {
    super::package_dirs(dir)
        .into_iter()
        .any(|dir| ide_extension::Manifest::load(&dir).is_ok_and(|m| !m.sidecars.is_empty()))
}

pub(super) fn add_package_files(pkg: &Package, files: &mut Vec<PathBuf>) -> Result<(), String> {
    for spec in &pkg.manifest.sidecars {
        if !spec.program.contains_key(SIDECAR_TARGET) {
            return Err(format!("sidecar {}: no program for {SIDECAR_TARGET}", spec.id));
        }
        for rel in spec.program.values() {
            let path = pkg.resolve(rel)?;
            let meta = std::fs::metadata(&path).map_err(|e| format!("{}: {e}", rel.display()))?;
            if !meta.is_file() || meta.len() > pkg.file_limit(rel) {
                return Err(format!("{}: expected a sidecar file of at most 64 MiB", rel.display()));
            }
            if !files.contains(rel) {
                files.push(rel.clone());
            }
        }
    }
    Ok(())
}

fn sha256(path: &Path) -> io::Result<String> {
    let metadata = std::fs::metadata(path)?;
    if !metadata.is_file() || metadata.len() > ide_extension::MAX_SIDECAR_FILE {
        return Err(io::Error::other("expected a sidecar file of at most 64 MiB"));
    }
    ide_tools::sources::sha256_file(path).map_err(|e| io::Error::other(e.message))
}

pub(super) fn pin_programs(pkg: &Package) -> Result<Pins, String> {
    let mut pins = Pins::new();
    for rel in pkg.manifest.sidecars.iter().flat_map(|spec| spec.program.values()) {
        if !pins.contains_key(rel) {
            let digest = sha256(&pkg.resolve(rel)?).map_err(|e| format!("{}: {e}", rel.display()))?;
            pins.insert(rel.clone(), digest);
        }
    }
    Ok(pins)
}

pub(super) fn write_pins(dir: &Path, pins: &Pins) -> io::Result<()> {
    if pins.is_empty() {
        return Ok(());
    }
    let dir = dunce::canonicalize(dir)?;
    for (rel, expected) in pins {
        let path = dunce::canonicalize(dir.join(rel))?;
        if !path.starts_with(&dir) {
            return Err(io::Error::other("sidecar executable must stay inside its package"));
        }
        verify(&path, expected)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = std::fs::metadata(&path)?.permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(&path, permissions)?;
        }
    }
    let mut tmp = tempfile::NamedTempFile::new_in(&dir)?;
    serde_json::to_writer(&mut tmp, pins)?;
    tmp.persist(dir.join(PINS_FILE)).map_err(|e| e.error)?;
    Ok(())
}

fn verify(path: &Path, expected: &str) -> io::Result<()> {
    if sha256(path)? != expected {
        return Err(io::Error::other(format!("sidecar SHA256 mismatch: {}", path.display())));
    }
    Ok(())
}

pub(super) struct Program {
    root: PathBuf,
    rel: PathBuf,
    args: Vec<String>,
    sha256: String,
}

impl Program {
    fn verified_path(&self) -> io::Result<PathBuf> {
        let root = dunce::canonicalize(&self.root)?;
        let path = dunce::canonicalize(root.join(&self.rel))?;
        if !path.starts_with(&root) || !path.is_file() {
            return Err(io::Error::other("sidecar executable must stay inside its package"));
        }
        verify(&path, &self.sha256)?;
        Ok(path)
    }
}

pub(super) fn programs(plugin: &LoadedPlugin, granted: &[Capability]) -> Result<Programs, String> {
    if plugin.manifest().sidecars.is_empty() {
        return Ok(Programs::new());
    }
    let pins = if plugin.source == PluginSource::Installed {
        let bytes = std::fs::read(plugin.dir().join(PINS_FILE)).map_err(|e| format!("sidecar install digest: {e}"))?;
        serde_json::from_slice::<Pins>(&bytes).map_err(|e| format!("sidecar install digest: {e}"))?
    } else {
        pin_programs(&plugin.pkg)?
    };
    plugin
        .manifest()
        .sidecars
        .iter()
        .filter(|spec| granted.contains(&Capability::Sidecar(spec.id.clone())))
        .map(|spec| {
            let rel =
                spec.program.get(SIDECAR_TARGET).ok_or_else(|| format!("sidecar {}: no local program", spec.id))?;
            let sha256 = pins.get(rel).ok_or_else(|| format!("sidecar {}: no install digest", spec.id))?.clone();
            Ok((
                spec.id.clone(),
                Arc::new(Program { root: plugin.dir().into(), rel: rel.clone(), args: spec.args.clone(), sha256 }),
            ))
        })
        .collect()
}

type WindowKey = (String, String); // window, sidecar id

#[derive(Default)]
struct Registry {
    plugins: HashMap<String, (Programs, HashMap<WindowKey, Arc<WindowSidecar>>)>,
    subscriptions: HashMap<String, Subscription>,
}

#[derive(Default)]
pub(super) struct Hub(Mutex<Registry>);

impl Hub {
    pub(super) fn activate(&self, plugin: &str, programs: Programs) {
        self.disable(plugin);
        self.0.lock().plugins.insert(plugin.into(), (programs, HashMap::new()));
    }

    fn stop(registry: &mut Registry, plugin: Option<&str>, window: Option<&str>) {
        let matches = |p: &str, w: &str| plugin.is_none_or(|id| p == id) && window.is_none_or(|label| w == label);
        registry.subscriptions.retain(|_, sub| !matches(&sub.session.plugin, &sub.session.window));
        registry.plugins.iter_mut().for_each(|(id, (_, windows))| {
            windows.retain(|(label, _), session| {
                if matches(id, label) {
                    session.stop.cancel();
                    false
                } else {
                    true
                }
            });
        });
    }

    pub(super) fn disable(&self, plugin: &str) {
        let mut registry = self.0.lock();
        Self::stop(&mut registry, Some(plugin), None);
        registry.plugins.remove(plugin);
    }

    pub(super) fn close_window(&self, window: &str) {
        let mut registry = self.0.lock();
        if !registry.plugins.is_empty() {
            Self::stop(&mut registry, None, Some(window));
        }
    }

    fn window(
        registry: &mut Registry,
        shared: &super::api::Shared,
        plugin: &str,
        window: &str,
        id: &str,
    ) -> IdeResult<Arc<WindowSidecar>> {
        let (programs, windows) = registry.plugins.get_mut(plugin).ok_or_else(|| {
            IdeError::new(ErrorKind::PermissionDenied, format!("sidecar:{id} is unavailable for {plugin}"))
        })?;
        let program = programs
            .get(id)
            .ok_or_else(|| IdeError::new(ErrorKind::PermissionDenied, format!("sidecar:{id} is not granted")))?;
        Ok(windows
            .entry((window.into(), id.into()))
            .or_insert_with(|| {
                Arc::new(WindowSidecar {
                    id: id.into(),
                    plugin: plugin.into(),
                    window: window.into(),
                    data_dir: shared.storage_dir(plugin).with_file_name("files"),
                    program: program.clone(),
                    stop: CancellationToken::new(),
                    media: OnceLock::new(),
                    sink: shared.sink.clone(),
                    ui: shared.ui.clone(),
                    start: AsyncMutex::default(),
                })
            })
            .clone())
    }

    fn session(
        &self,
        shared: &super::api::Shared,
        plugin: &str,
        window: &str,
        id: &str,
    ) -> IdeResult<Arc<WindowSidecar>> {
        let closed = shared.closed_clients.lock();
        if closed.contains(window) {
            return Err(IdeError::cancelled());
        }
        Self::window(&mut self.0.lock(), shared, plugin, window, id)
    }

    fn subscribe(
        &self,
        shared: &super::api::Shared,
        plugin: &str,
        window: &str,
        id: &str,
        channel: &str,
    ) -> IdeResult<(String, Arc<WindowSidecar>)> {
        let closed = shared.closed_clients.lock();
        if closed.contains(window) {
            return Err(IdeError::cancelled());
        }
        let mut registry = self.0.lock();
        let session = Self::window(&mut registry, shared, plugin, window, id)?;
        let key = token()?;
        let receiver = session.media.get_or_init(Arc::default).subscribe(channel)?;
        registry.subscriptions.insert(key.clone(), Subscription { session: session.clone(), receiver });
        Ok((key, session))
    }

    fn unsubscribe(&self, window: &str, id: &str) {
        let mut registry = self.0.lock();
        if registry.subscriptions.get(id).is_some_and(|sub| sub.session.window == window) {
            registry.subscriptions.remove(id);
        }
    }

    fn subscription(&self, window: &str, id: &str) -> IdeResult<Arc<Receiver>> {
        self.0
            .lock()
            .subscriptions
            .get(id)
            .filter(|sub| sub.session.window == window)
            .map(|sub| sub.receiver.clone())
            .ok_or_else(|| IdeError::not_found("media subscription is closed"))
    }

    pub fn claim_web(&self, ticket: &str) -> Option<(String, Arc<Receiver>)> {
        let registry = self.0.lock();
        let sub = registry.subscriptions.get(ticket)?;
        sub.receiver.claim_web().then(|| (sub.session.window.clone(), sub.receiver.clone()))
    }
}

impl Drop for Hub {
    fn drop(&mut self) {
        Self::stop(self.0.get_mut(), None, None);
    }
}

struct Subscription {
    session: Arc<WindowSidecar>,
    receiver: Arc<Receiver>,
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.receiver.close();
    }
}

struct WindowSidecar {
    id: String,
    plugin: String,
    window: String,
    data_dir: PathBuf,
    program: Arc<Program>,
    stop: CancellationToken,
    media: OnceLock<Arc<Media>>,
    sink: Arc<dyn super::PluginEventSink>,
    ui: Arc<ide_extension::UiStore>,
    start: AsyncMutex<Start>,
}

#[derive(Default)]
struct Start {
    peer: Option<Arc<peer::Peer>>,
    attempted: bool,
    restarts: VecDeque<Instant>,
}

impl WindowSidecar {
    async fn peer(self: &Arc<Self>) -> IdeResult<Arc<peer::Peer>> {
        let mut state = self.start.lock().await;
        if self.stop.is_cancelled() {
            return Err(IdeError::cancelled());
        }
        if let Some(peer) = state.peer.as_ref().filter(|peer| !peer.closed.is_cancelled()) {
            return Ok(peer.clone());
        }
        if state.attempted {
            let now = Instant::now();
            state.restarts.retain(|&time| now.duration_since(time) < Duration::from_secs(60));
            if state.restarts.len() >= 3 {
                return Err(IdeError::unavailable("sidecar restart limit reached"));
            }
            let delay = Duration::from_millis(250 << state.restarts.len());
            let elapsed = state.restarts.back().map_or(Duration::ZERO, |time| time.elapsed());
            tokio::select! {
                _ = tokio::time::sleep(delay.saturating_sub(elapsed)) => {}
                _ = self.stop.cancelled() => return Err(IdeError::cancelled()),
            }
            state.restarts.push_back(Instant::now());
        }
        state.attempted = true;
        let peer = peer::start(self).await?;
        state.peer = Some(peer.clone());
        Ok(peer)
    }

    async fn ensure_started(self: &Arc<Self>) -> IdeResult<Arc<peer::Peer>> {
        let peer = self.peer().await?;
        let Some(media) = self.media.get() else { return Ok(peer) };
        let mut observed = peer.clone();
        let session = Arc::downgrade(self);
        if observed.watch_media(media) {
            tokio::spawn(async move {
                loop {
                    observed.closed.cancelled().await;
                    let Some(session) = session.upgrade() else { return };
                    if session.stop.is_cancelled() || !session.media.get().is_some_and(|media| media.is_visible()) {
                        return;
                    }
                    let mut restarted = None;
                    for _ in 0..3 {
                        if !session.media.get().is_some_and(|media| media.is_visible()) || session.stop.is_cancelled() {
                            return;
                        }
                        match session.peer().await {
                            Ok(peer) => {
                                restarted = Some(peer);
                                break;
                            }
                            Err(error) => tracing::warn!(
                                plugin = %session.plugin, window = %session.window, sidecar = %session.id,
                                "sidecar restart: {}", error.message,
                            ),
                        }
                    }
                    let Some(peer) = restarted else { return };
                    if !peer.watch_media(session.media.get().expect("media supervision is active")) {
                        return;
                    }
                    observed = peer;
                }
            });
        }
        Ok(peer)
    }
}

fn token() -> IdeResult<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| IdeError::internal(e.to_string()))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

#[derive(Clone, Debug, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct MediaSubscription {
    pub id: String,
}

impl PluginHost {
    fn sidecar_view(&self, plugin: &str, view: &str, root: Option<&Path>) -> IdeResult<String> {
        let owner = self.get(plugin)?;
        if owner.dev_root.as_deref().is_some_and(|r| Some(r) != root) {
            return Err(IdeError::new(ErrorKind::PermissionDenied, "the sidecar belongs to another project"));
        }
        self.ui
            .items("views", Some(plugin))
            .into_iter()
            .find(|i| i.key == view)
            .and_then(|i| i.decl["sidecar"].as_str().map(str::to_owned))
            .ok_or_else(|| IdeError::not_found("this view has no sidecar"))
    }

    pub async fn sidecar_view_message(
        &self,
        plugin: &str,
        window: &str,
        view: &str,
        root: Option<&Path>,
        data: Value,
    ) -> IdeResult<()> {
        let id = self.sidecar_view(plugin, view, root)?;
        let session = self.shared.sidecars.session(&self.shared, plugin, window, &id)?;
        session.ensure_started().await?.notify("view/message", json!({"data":data})).await
    }

    pub async fn subscribe_sidecar_media(
        &self,
        plugin: &str,
        window: &str,
        view: &str,
        root: Option<&Path>,
        channel: &str,
    ) -> IdeResult<MediaSubscription> {
        let id = self.sidecar_view(plugin, view, root)?;
        let (key, session) = self.shared.sidecars.subscribe(&self.shared, plugin, window, &id, channel)?;
        let pending = PendingSubscription { plugins: self, window, key: &key };
        session.ensure_started().await?;
        std::mem::forget(pending);
        Ok(MediaSubscription { id: key })
    }

    pub async fn next_sidecar_frame(&self, window: &str, id: &str) -> IdeResult<bytes::Bytes> {
        self.shared.sidecars.subscription(window, id)?.next().await
    }

    pub fn unsubscribe_sidecar_media(&self, window: &str, id: &str) {
        self.shared.sidecars.unsubscribe(window, id);
    }

    pub(crate) fn claim_web_sidecar_media(&self, ticket: &str) -> Option<(String, Arc<MediaReceiver>)> {
        self.shared.sidecars.claim_web(ticket)
    }
}

struct PendingSubscription<'a> {
    plugins: &'a PluginHost,
    window: &'a str,
    key: &'a str,
}

impl Drop for PendingSubscription<'_> {
    fn drop(&mut self) {
        self.plugins.unsubscribe_sidecar_media(self.window, self.key);
    }
}

pub(super) struct Call<'a> {
    pub method: &'a str,
    pub params: Value,
    pub cancel: &'a CancellationToken,
    pub timeout: Duration,
    pub call_id: Option<&'a str>,
}

impl super::api::Shared {
    pub(super) async fn call_sidecar(&self, plugin: &str, window: &str, id: &str, call: Call<'_>) -> IdeResult<Value> {
        let session = self.sidecars.session(self, plugin, window, id)?;
        let timeout = call.timeout;
        let cancel = call.cancel;
        let invoke = async {
            let started = Instant::now();
            let peer = session.ensure_started().await?;
            peer.call(Call { timeout: timeout.saturating_sub(started.elapsed()), ..call }).await
        };
        tokio::select! {
            _ = cancel.cancelled() => Err(IdeError::cancelled()),
            result = tokio::time::timeout(timeout, invoke) =>
                result.map_err(|_| IdeError::new(ErrorKind::TimedOut, "sidecar call timed out"))?,
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::plugins::{Consent, PluginEvent};
    use std::os::unix::fs::PermissionsExt;

    const PLUGIN: &str = "test.sidecar";
    const SCRIPT: &str = r#"#!/bin/sh
set -eu
sleep 60 &
child=$!
printf '%s %s\n' "$$" "$child" > "$TW_PLUGIN_DATA_DIR/$TW_WINDOW.pid"
while IFS= read -r line; do
    id=${line#*\"id\":}
    id=${id%%,*}
    case "$line" in
        *'"method":"initialize"'*)
            printf '{"jsonrpc":"2.0","id":%s,"result":{"capabilities":{}}}\n' "$id" ;;
        *'"method":"tool/call"'*)
            printf '{"jsonrpc":"2.0","id":%s,"result":{"text":"%s"}}\n' "$id" "$TW_WINDOW" ;;
    esac
done
"#;

    struct Fixture {
        dir: tempfile::TempDir,
        host: Arc<PluginHost>,
        source: PathBuf,
        events: Arc<Mutex<Vec<(Option<String>, PluginEvent)>>>,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let source = dir.path().join("source");
            std::fs::create_dir_all(source.join("web")).unwrap();
            std::fs::create_dir_all(source.join("bin")).unwrap();
            std::fs::write(source.join("web/index.html"), "<p>Sidecar</p>").unwrap();
            std::fs::write(source.join("args.json"), r#"{"type":"object"}"#).unwrap();
            let executable = source.join("bin/agent");
            std::fs::write(&executable, SCRIPT).unwrap();
            std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::write(
                source.join("plugin.toml"),
                format!(
                    r#"
id = "{PLUGIN}"
name = "Sidecar test"
version = "1.0.0"
engines.thoughtworks = "^1.19"

[[contributes.sidecars]]
id = "agent"
program.{SIDECAR_TARGET} = "bin/agent"

[[contributes.views]]
id = "test"
title = "Test"
web = "web/index.html"
sidecar = "agent"

[[contributes.mcpTools]]
name = "echo"
description = "Get the invoking window"
inputSchema = "args.json"
readOnly = true
destructive = false
handler = "sidecar:agent"
"#
                ),
            )
            .unwrap();
            let events: Arc<Mutex<Vec<(Option<String>, PluginEvent)>>> = Arc::default();
            let sink_events = events.clone();
            let host = Arc::new(
                PluginHost::new(
                    dir.path().join("plugins"),
                    Arc::new(move |client: Option<&str>, event| {
                        sink_events.lock().push((client.map(str::to_owned), event));
                    }),
                    Default::default(),
                )
                .unwrap(),
            );
            Self { dir, host, source, events }
        }

        fn install(&self) {
            let preview = self.host.preview_install(&self.source).unwrap();
            assert!(
                preview
                    .capabilities
                    .iter()
                    .any(|cap| cap.id == "sidecar:agent" && cap.risk == ide_extension::Risk::High)
            );
            assert!(self.host.package_files_in(&self.source).unwrap().contains(&PathBuf::from("bin/agent")));
            self.host.install_from_dir(&self.source, &Consent::all()).unwrap();
        }

        async fn call(&self, window: &str) -> IdeResult<String> {
            let host = self.host.clone();
            let invocation = ide_plugin::Invocation {
                client: Some(window.into()),
                workspace_root: Some(self.dir.path().into()),
                ..Default::default()
            };
            tokio::task::spawn_blocking(move || {
                host.call_mcp_tool(PLUGIN, "echo", "{}", invocation, &CancellationToken::new())
            })
            .await
            .unwrap()
        }

        fn pids(&self, window: &str) -> Vec<u32> {
            let file = self.host.shared.storage_dir(PLUGIN).with_file_name("files").join(format!("{window}.pid"));
            std::fs::read_to_string(file).unwrap().split_whitespace().map(|pid| pid.parse().unwrap()).collect()
        }
    }

    async fn assert_stopped(pids: &[u32]) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while pids.iter().any(|&pid| {
                #[cfg(target_os = "linux")]
                if std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| s.contains(") Z ")) {
                    return false;
                }
                ide_core::process::process_alive(pid)
            }) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("sidecar process group exited");
    }

    #[tokio::test]
    async fn digest_mismatch_is_refused_before_starting_a_process() {
        let f = Fixture::new();
        f.install();
        let dir = f.host.get(PLUGIN).unwrap().dir().to_owned();
        std::fs::write(dir.join("bin/agent"), format!("{SCRIPT}\n# modified\n")).unwrap();
        f.host.reload(PLUGIN).unwrap();
        let error = f.call("a").await.unwrap_err();
        assert!(error.message.contains("SHA256 mismatch"), "{error:?}");
        assert!(!f.host.shared.storage_dir(PLUGIN).with_file_name("files").exists());
    }

    #[tokio::test]
    async fn sidecar_sessions_are_lazy_and_clean_up_the_window_and_process_group() {
        let f = Fixture::new();
        f.install();
        assert!(!f.host.shared.storage_dir(PLUGIN).with_file_name("files").exists());
        assert_eq!(f.call("a").await.unwrap(), "a");
        assert!(f.events.lock().iter().any(|(client, event)| {
            client.as_deref() == Some("a")
                && matches!(event, PluginEvent::RevealView { plugin_id, view } if plugin_id == PLUGIN && view == "test")
        }));
        assert_eq!(f.call("b").await.unwrap(), "b");
        let a = f.pids("a");
        let b = f.pids("b");
        assert_ne!(a, b);
        assert_eq!(f.call("a").await.unwrap(), "a");
        assert_eq!(f.pids("a"), a, "same window reuses the sidecar");

        f.host.forget_client("a");
        assert_stopped(&a).await;
        assert_eq!(f.call("a").await.unwrap_err().kind, ErrorKind::Cancelled);
        assert!(ide_core::process::process_alive(b[0]));
        f.host.set_enabled(PLUGIN, false).unwrap();
        assert_stopped(&b).await;

        f.host.set_enabled(PLUGIN, true).unwrap();
        f.host.reopen_client("a");
        assert_eq!(f.call("a").await.unwrap(), "a");
        let a = f.pids("a");
        f.host.uninstall(PLUGIN).unwrap();
        assert_stopped(&a).await;
        assert!(f.call("a").await.is_err());
    }

    #[test]
    fn missing_local_target_is_rejected_before_install() {
        let f = Fixture::new();
        let path = f.source.join("plugin.toml");
        let manifest = std::fs::read_to_string(&path).unwrap().replace(SIDECAR_TARGET, "test-test-target");
        std::fs::write(path, manifest).unwrap();
        assert!(f.host.preview_install(&f.source).unwrap_err().message.contains("no program for"));
    }
}
