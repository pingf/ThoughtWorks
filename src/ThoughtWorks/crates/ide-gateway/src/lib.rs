//! Local, authenticated, same-protocol model gateway for the ThoughtWorks Host.
//! See the crate README for persistence, accounting and protocol boundaries.
mod config;
pub use config::migrate_bindings;
mod cursor;
mod http;
mod kiro;
pub mod model;
mod routing;
mod usage;

pub use model::*;

use config::{Secrets, Storage};
use futures::FutureExt;
use ide_core::{IdeError, IdeResult, error::ErrorKind};
use parking_lot::Mutex;
use routing::Scheduler;
use salvo::{Server, conn::tcp::TcpAcceptor};
use std::{
    collections::HashSet,
    path::PathBuf,
    sync::{Arc, Weak},
    time::Duration,
};
use tokio::{
    sync::{Mutex as AsyncMutex, watch},
    task::AbortHandle,
};
use tokio_util::sync::CancellationToken;
use usage::UsageStore;
use uuid::Uuid;

pub struct GatewayService {
    storage: Storage,
    state: Arc<Mutex<State>>,
    lifecycle: AsyncMutex<()>,
    usage_store: Arc<Mutex<UsageStore>>,
    /// Rebuilt when System Settings > HTTP Proxy or Gateway's own proxy settings change.
    client: Mutex<Option<(Arc<ide_core::proxy_settings::ProxySettings>, GatewayProxyConfig, reqwest::Client)>>,
    cursor_logins: cursor::CursorLoginManager,
    local_token: String,
}

struct State {
    config: GatewayConfig,
    secrets: Secrets,
    load_error: Option<IdeError>,
    status: GatewayStatus,
    bound_port: Option<u16>,
    runtime: Option<Runtime>,
    scheduler: Scheduler,
}

struct Runtime {
    handle: salvo::server::ServerHandle,
    abort: AbortHandle,
    cancel: CancellationToken,
    done: watch::Receiver<bool>,
    active: watch::Receiver<usize>,
}

impl GatewayService {
    pub fn new(config_dir: PathBuf, data_dir: PathBuf) -> Self {
        let usage_store = UsageStore::new(&config_dir, &data_dir);
        let storage = Storage::new(config_dir);
        let (config, secrets, load_error) = match storage.load() {
            Ok((config, secrets)) => (config, secrets, None),
            Err(e) => (GatewayConfig::default(), Secrets::new(), Some(e)),
        };
        let status =
            GatewayStatus { running: false, base_url: None, error: load_error.as_ref().map(|e| e.message.clone()) };
        let _ = rustls::crypto::ring::default_provider().install_default();
        Self {
            storage,
            state: Arc::new(Mutex::new(State {
                config,
                secrets,
                load_error,
                status,
                bound_port: None,
                runtime: None,
                scheduler: Scheduler::default(),
            })),
            lifecycle: AsyncMutex::new(()),
            usage_store: Arc::new(Mutex::new(usage_store)),
            client: Mutex::new(None),
            cursor_logins: cursor::CursorLoginManager::default(),
            local_token: format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple()),
        }
    }

    /// Check persisted configuration before a host starts an agent using it.
    pub fn ensure_ready(&self) -> IdeResult<()> {
        self.state.lock().ready()
    }

    /// Loading errors remain inspectable in status; save/start/probe fail closed.
    pub fn snapshot(&self) -> IdeResult<GatewaySnapshot> {
        let state = self.state.lock();
        let mut status = state.status.clone();
        if status.error.is_none() {
            status.error = self.usage_store.lock().error.clone();
        }
        Ok(GatewaySnapshot { config: state.config.clone(), status })
    }

    pub fn save(&self, mut config: GatewayConfig, updates: Vec<ProviderSecretUpdate>) -> IdeResult<GatewaySnapshot> {
        let mut state = self.state.lock();
        state.ready()?;
        if config.revision != state.config.revision {
            return Err(IdeError::new(ErrorKind::OutOfSync, "gateway revision changed; reload before saving"));
        }
        config::migrate_bindings(&mut config);
        config.settings.proxy = config.settings.proxy.sanitized();
        config::validate(&config)?;
        if state.status.running && config.settings.port != state.config.settings.port {
            return Err(IdeError::invalid("stop the gateway before changing its port"));
        }
        let mut secrets = state.secrets.clone();
        secrets.retain(|id, _| config.providers.iter().any(|p| &p.id == id));
        let mut updated = HashSet::new();
        for update in updates {
            if !updated.insert(update.provider_id.clone())
                || !config.providers.iter().any(|p| p.id == update.provider_id)
            {
                return Err(IdeError::invalid("secret update must reference a unique configured provider"));
            }
            if update.api_key.is_empty() {
                secrets.remove(&update.provider_id);
            } else {
                config::validate_key(&update.api_key)?;
                secrets.insert(update.provider_id, update.api_key);
            }
        }
        config.revision = config
            .revision
            .checked_add(1)
            .filter(|r| *r < (1_u64 << 53))
            .ok_or_else(|| IdeError::invalid("gateway revision exhausted"))?;
        config::apply_flags(&mut config, &secrets);
        self.storage.save(&config, &secrets, state.config.revision)?;
        state.config = config;
        state.secrets = secrets;
        state.scheduler = Scheduler::default();
        Ok(GatewaySnapshot { config: state.config.clone(), status: state.status.clone() })
    }

    /// Internal loopback URL currently bound by the running gateway, for in-process injection
    /// into bound ThoughtWorks agents only (never exposed to external clients or UI).
    pub fn internal_base_url(&self) -> Option<String> {
        self.state.lock().bound_port.map(|port| format!("http://127.0.0.1:{port}"))
    }

    pub async fn start(self: &Arc<Self>) -> IdeResult<GatewayStatus> {
        self.start_with_port(None).await
    }

    /// Starts the gateway on an OS-assigned ephemeral loopback port (`127.0.0.1:0`) for internal
    /// bound agents, avoiding static port conflicts and external port exposure.
    pub async fn start_internal(self: &Arc<Self>) -> IdeResult<GatewayStatus> {
        self.start_with_port(Some(0)).await
    }

    async fn start_with_port(self: &Arc<Self>, override_port: Option<u16>) -> IdeResult<GatewayStatus> {
        let _lifecycle = self.lifecycle.lock().await;
        let interrupted_stop = self.state.lock().runtime.as_ref().is_some_and(|r| r.cancel.is_cancelled());
        if interrupted_stop {
            self.stop_runtime().await?;
        }
        let mut state = self.state.lock();
        state.ready()?;
        self.client_with_proxy(&state.config.settings.proxy)?;
        if state.status.running {
            return Ok(state.status.clone());
        }
        // Binding synchronously avoids a cancellation window between reserving the
        // port and publishing the runtime. No lock is held over an await.
        let requested_port = override_port.unwrap_or(state.config.settings.port);
        let bound = (|| -> IdeResult<(u16, TcpAcceptor)> {
            let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, requested_port))?;
            let actual_port = listener.local_addr()?.port();
            listener.set_nonblocking(true)?;
            let acceptor = TcpAcceptor::try_from(tokio::net::TcpListener::from_std(listener)?)?;
            Ok((actual_port, acceptor))
        })();
        let (actual_port, acceptor) = match bound {
            Ok(value) => value,
            Err(e) => {
                state.status.error = Some(if override_port == Some(0) {
                    format!("cannot start internal gateway listener: {}", e.message)
                } else {
                    format!("cannot bind 127.0.0.1:{requested_port}: {}", e.message)
                });
                return Err(e);
            }
        };
        let server = Server::new(acceptor).max_connections(64);
        let handle = server.handle();
        let cancel = CancellationToken::new();
        let (active_tx, active) = watch::channel(0);
        let router = http::router(Arc::downgrade(self), cancel.clone(), active_tx);
        let weak_state = Arc::downgrade(&self.state);
        let (done_tx, done) = watch::channel(false);
        let mut exit =
            ServerExit { state: weak_state, done: done_tx, error: Some("gateway server task was cancelled".into()) };
        let task = tokio::spawn(async move {
            exit.error = match std::panic::AssertUnwindSafe(server.try_serve(router)).catch_unwind().await {
                Ok(Ok(())) => None,
                Ok(Err(_)) => Some("gateway server failed".into()),
                Err(_) => Some("gateway server task panicked".into()),
            };
            drop(exit);
        });
        state.runtime = Some(Runtime { handle, abort: task.abort_handle(), cancel, done, active });
        state.bound_port = Some(actual_port);
        state.status = GatewayStatus {
            running: true,
            base_url: if override_port == Some(0) {
                None
            } else {
                Some(format!("http://127.0.0.1:{actual_port}"))
            },
            error: None,
        };
        Ok(state.status.clone())
    }

    pub async fn stop(&self) -> IdeResult<GatewayStatus> {
        let _lifecycle = self.lifecycle.lock().await;
        self.stop_runtime().await?;
        Ok(self.state.lock().status.clone())
    }

    async fn stop_runtime(&self) -> IdeResult<()> {
        let runtime = {
            let state = self.state.lock();
            state
                .runtime
                .as_ref()
                .map(|r| (r.handle.clone(), r.abort.clone(), r.cancel.clone(), r.done.clone(), r.active.clone()))
        };
        if let Some((handle, abort, cancel, mut done, mut active)) = runtime {
            cancel.cancel();
            handle.stop_graceful(Some(Duration::from_secs(2)));
            let wait = async {
                while !*done.borrow_and_update() {
                    if done.changed().await.is_err() {
                        break;
                    }
                }
                while *active.borrow_and_update() != 0 {
                    if active.changed().await.is_err() {
                        break;
                    }
                }
            };
            if tokio::time::timeout(Duration::from_secs(3), wait).await.is_err() {
                handle.stop_forceful();
                abort.abort();
                return Err(IdeError::new(ErrorKind::TimedOut, "gateway shutdown exceeded its deadline; task aborted"));
            }
            self.state.lock().runtime = None;
        }
        Ok(())
    }

    /// A random token valid for this service instance, including across restarts.
    pub fn token(&self) -> IdeResult<String> {
        Ok(self.local_token.clone())
    }

    pub fn usage(&self, query: UsageQuery) -> IdeResult<GatewayUsageReport> {
        self.usage_store.lock().report(query)
    }

    pub async fn probe(&self, id: &str) -> IdeResult<ProviderProbe> {
        let (provider, key, timeout) = {
            let state = self.state.lock();
            state.ready()?;
            let p = state
                .config
                .providers
                .iter()
                .find(|p| p.id == id)
                .cloned()
                .ok_or_else(|| IdeError::not_found("provider not found"))?;
            (p, state.secrets.get(id).cloned(), Duration::from_secs(u64::from(state.config.settings.timeout_seconds)))
        };
        http::probe(&self.client()?, provider, key, timeout).await
    }

    /// Starts a PKCE browser OAuth login session to bind a single Cursor provider.
    /// Fails if a Cursor provider is already bound; unbind it first before binding another account.
    pub fn cursor_login_start(&self, open_browser: bool) -> IdeResult<CursorLoginStart> {
        {
            let state = self.state.lock();
            state.ready()?;
            if state.config.providers.iter().any(cursor::is_cursor_provider) {
                return Err(IdeError::invalid(
                    "A Cursor provider is already bound. Unbind the existing Cursor provider first before binding another account.",
                ));
            }
        }
        self.cursor_logins.start(open_browser)
    }

    /// Polls a pending Cursor OAuth login session and returns the account's authorization key
    /// and discovered metadata once signed in.
    pub async fn cursor_login_poll(&self, session_id: &str) -> IdeResult<CursorLoginPoll> {
        let client = self.client()?;
        self.cursor_logins.poll(&client, session_id).await
    }

    /// Cancels a pending Cursor OAuth login session.
    pub fn cursor_login_cancel(&self, session_id: &str) {
        self.cursor_logins.cancel(session_id);
    }

    /// Checks local `kiro-cli` authentication status and discovers available models when signed in.
    pub async fn kiro_status(&self) -> IdeResult<KiroProviderStatus> {
        kiro::status().await
    }

    /// Runs `kiro-cli login` with the chosen login method and returns the refreshed Kiro status.
    /// Fails if a Kiro provider is already bound; unbind it first before binding another account.
    pub async fn kiro_login(
        &self,
        method: &str,
        identity_provider: Option<&str>,
        region: Option<&str>,
    ) -> IdeResult<KiroProviderStatus> {
        {
            let state = self.state.lock();
            state.ready()?;
            if state.config.providers.iter().any(kiro::is_kiro_provider) {
                return Err(IdeError::invalid(
                    "A Kiro provider is already bound. Unbind the existing Kiro provider first before binding another account.",
                ));
            }
        }
        kiro::login(method, identity_provider, region).await
    }

    /// Signs out of the local `kiro-cli` session via `kiro-cli logout`.
    pub async fn kiro_logout(&self) -> IdeResult<()> {
        kiro::logout().await
    }

    /// The upstream client for Model Gateway's effective proxy settings.
    pub(crate) fn client(&self) -> IdeResult<reqwest::Client> {
        let gateway_proxy = self.state.lock().config.settings.proxy.clone();
        self.client_with_proxy(&gateway_proxy)
    }

    /// Returns an upstream client honoring an explicit caller proxy override (e.g. ThoughtReverie),
    /// falling back to Model Gateway's own proxy settings when the override is `Inherit`.
    pub(crate) fn client_for(&self, proxy_override: Option<&GatewayProxyConfig>) -> IdeResult<reqwest::Client> {
        if let Some(ov) = proxy_override
            && ov.mode != GatewayProxyMode::Inherit
        {
            return self.client_with_proxy(ov);
        }
        self.client()
    }

    fn client_with_proxy(&self, proxy_override: &GatewayProxyConfig) -> IdeResult<reqwest::Client> {
        let ide_proxy = Arc::new(ide_core::proxy_settings::proxy_for(ide_core::proxy_settings::ProxyScope::Agent));
        let mut cached = self.client.lock();
        if let Some((settings, cached_override, client)) = cached.as_ref()
            && **settings == *ide_proxy
            && cached_override == proxy_override
        {
            return Ok(client.clone());
        }
        let client = build_client_with_override(&ide_proxy, proxy_override)?;
        *cached = Some((ide_proxy, proxy_override.clone(), client.clone()));
        Ok(client)
    }
}

/// Applies an independent [`GatewayProxyConfig`] (or falls back to IDE `fallback` proxy settings
/// when `mode == Inherit`) to `builder` and builds a `reqwest::Client`.
pub fn build_http_client_with_proxy(
    builder: reqwest::ClientBuilder,
    proxy_override: &GatewayProxyConfig,
    fallback: &ide_core::proxy_settings::ProxySettings,
) -> IdeResult<reqwest::Client> {
    use ide_core::proxy_settings::{ProxyMode, ProxyRoute};
    let builder = match proxy_override.mode {
        GatewayProxyMode::Direct => builder.no_proxy(),
        GatewayProxyMode::Custom => {
            let url = proxy_override.normalized_url()?;
            let no_proxy = proxy_override.effective_no_proxy();
            let proxy = reqwest::Proxy::all(&url)
                .map_err(|_| IdeError::invalid("invalid custom proxy URL"))?
                .no_proxy(reqwest::NoProxy::from_string(&no_proxy));
            builder.proxy(proxy)
        }
        GatewayProxyMode::Inherit => match fallback.mode {
            // reqwest's default: `HTTP(S)_PROXY` / `NO_PROXY` and the system proxy.
            ProxyMode::Auto => builder,
            ProxyMode::None => builder.no_proxy(),
            ProxyMode::Manual => {
                let proxy = fallback.clone();
                builder.proxy(reqwest::Proxy::custom(move |url| match proxy.route(url.host_str()) {
                    ProxyRoute::Via(via) => Some(via),
                    ProxyRoute::Direct | ProxyRoute::System => None,
                }))
            }
        },
    };
    builder.build().map_err(|_| IdeError::unavailable("cannot initialize gateway HTTP client"))
}

/// Upstream client: no redirects, retries or decompression (bodies are relayed as
/// they are), routed like the IDE's other HTTP clients.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn build_client(proxy: &ide_core::proxy_settings::ProxySettings) -> IdeResult<reqwest::Client> {
    build_client_with_override(proxy, &GatewayProxyConfig::default())
}

pub(crate) fn build_client_with_override(
    ide_proxy: &ide_core::proxy_settings::ProxySettings,
    proxy_override: &GatewayProxyConfig,
) -> IdeResult<reqwest::Client> {
    let builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .referer(false)
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .connect_timeout(Duration::from_secs(10));
    build_http_client_with_proxy(builder, proxy_override, ide_proxy)
}

impl State {
    fn ready(&self) -> IdeResult<()> {
        self.load_error.clone().map_or(Ok(()), Err)
    }
}

struct ServerExit {
    state: Weak<Mutex<State>>,
    done: watch::Sender<bool>,
    error: Option<String>,
}
impl Drop for ServerExit {
    fn drop(&mut self) {
        if let Some(state) = self.state.upgrade() {
            let mut state = state.lock();
            state.bound_port = None;
            state.status.running = false;
            state.status.base_url = None;
            state.status.error = self.error.take();
        }
        let _ = self.done.send(true);
    }
}
impl Drop for GatewayService {
    fn drop(&mut self) {
        if let Some(runtime) = self.state.lock().runtime.as_ref() {
            runtime.cancel.cancel();
            runtime.handle.stop_forceful();
            runtime.abort.abort();
        }
    }
}

#[cfg(test)]
mod tests;
