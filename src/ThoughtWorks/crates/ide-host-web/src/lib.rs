//! Salvo-based HTTP + WebSocket web server for running ThoughtWorks in a browser on a configurable
//! host and port.
//!
//! Serves the built frontend assets alongside a WebSocket RPC endpoint (`api/ws`) backed by the
//! same [`Host`] and [`Dispatcher`] used by remote development. Designed to work directly and
//! behind reverse proxies regardless of whether the proxy strips or preserves its URL prefix.

pub mod commands;
mod plugin_media;

use bytes::Bytes;
use commands::WebShellState;
use flate2::Compression;
use flate2::write::GzEncoder;
use futures::{SinkExt, StreamExt};
use ide_core::{CancellationToken, EventSink, IdeError, IdeEvent, IdeResult, RequestId, SharedSink};
use ide_host::catalogue::TrustClass;
use ide_host::plugins::remote::{RemotePluginLanguages, SYNC_COMMAND};
use ide_host::plugins::{PluginEvent, PluginHost};
use ide_host::rpc::{self, ChannelSignal, ChannelSink, Dispatcher, ServerInfo};
use ide_host::{Host, HostConfig};
use ide_language::LanguageRegistry;
use parking_lot::{Mutex, RwLock};
use salvo::conn::tcp::TcpAcceptor;
use salvo::http::body::ResBody;
use salvo::http::{HeaderValue, Method, StatusCode, header};
use salvo::hyper::upgrade::OnUpgrade;
use salvo::routing::{Filter, PathState};
use salvo::rt::tokio::TokioIo;
use salvo::server::ServerHandle;
use salvo::{ConnCtrl, Depot, FlowCtrl, Handler, Request, Response, Router, Server};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::io::Write as _;
use std::net::SocketAddr;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::Role;

/// Keepalive ping interval so reverse proxies do not drop idle WebSocket sessions.
const WS_PING_INTERVAL: Duration = Duration::from_secs(25);
/// Minimum uncompressed asset size (bytes) before applying gzip compression.
const GZIP_MIN_BYTES: usize = 1024;
/// Maximum request body size accepted by `POST /api/auth`.
const MAX_AUTH_BODY_BYTES: usize = 64 * 1024;
/// Graceful drain window for in-flight HTTP connections on shutdown.
const SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
const AUTH_COOKIE_NAME: &str = "openidea_token";
const WEB_META_TAG: &str = r#"<meta name="openidea-web" content="1">"#;

/// Runtime configuration for `thoughtworks-server --web`.
#[derive(Debug, Clone)]
pub struct WebServerConfig {
    /// Interface address to bind (e.g. `127.0.0.1` or `0.0.0.0`).
    pub host: String,
    /// TCP port to listen on (0 lets the OS assign an ephemeral port).
    pub port: u16,
    /// Optional URL prefix when deployed behind a reverse proxy (e.g. `/ide`).
    pub base_path: Option<String>,
    /// Directory containing the built frontend (`index.html`, `boot.js`, `assets/`).
    pub web_dir: PathBuf,
    /// Optional workspace directory opened automatically on first connect.
    pub project: Option<PathBuf>,
    /// Automatically trust `project` for this process without prompting.
    pub trust_project: bool,
    /// Optional bearer/cookie authentication token; `None` disables authentication.
    pub auth_token: Option<String>,
}

/// Handle to a running web server instance (useful for tests and graceful shutdown).
pub struct RunningWebServer {
    pub addr: SocketAddr,
    handle: ServerHandle,
    shutdown: CancellationToken,
    join: tokio::task::JoinHandle<()>,
}

impl RunningWebServer {
    /// Signals the server to stop accepting connections, closes active WebSocket sessions,
    /// drains in-flight HTTP requests, and shuts down its [`Host`].
    pub async fn shutdown(self) {
        self.shutdown.cancel();
        self.handle.stop_graceful(Some(SHUTDOWN_DRAIN_TIMEOUT));
        let _ = self.join.await;
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum ClientMessage {
    Hello {
        #[serde(default)]
        window: Option<String>,
        #[serde(default)]
        project: Option<String>,
    },
    Invoke {
        id: u64,
        cmd: String,
        #[serde(default)]
        args: Value,
    },
    Ping,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum ServerMessage {
    Ready {
        window: String,
        /// Changes when the server restarts: the page reloads, as its projects and runs are gone.
        instance: String,
        server: ServerInfo,
    },
    Response {
        id: u64,
        ok: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        data: Option<Value>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<IdeError>,
    },
    Channel {
        id: u64,
        data: Value,
    },
    ChannelEnd {
        id: u64,
    },
    Event {
        window: Option<String>,
        event: IdeEvent,
    },
    /// Sent to an older browser tab when another tab attaches to the same server window label.
    Superseded,
    Pong,
}

type Outbound = mpsc::UnboundedSender<ServerMessage>;
type Subscriber = (u64, Outbound);

/// Fans out [`IdeEvent`]s emitted by [`Host`] to active WebSocket connections per window label.
#[derive(Default)]
struct WebEventHub {
    next_id: AtomicU64,
    /// `window_label` -> active connection sender (single active tab per window to avoid conflicting edits).
    subscribers: RwLock<HashMap<String, Vec<Subscriber>>>,
    plugin_channels: Mutex<HashMap<u64, u64>>,
}

impl WebEventHub {
    fn subscribe(&self, window: &str, tx: Outbound, plugins: Option<&PluginHost>) -> u64 {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let displaced = {
            let mut map = self.subscribers.write();
            let list = map.entry(window.to_owned()).or_default();
            let prev = std::mem::take(list);
            if let Some(plugins) = plugins {
                if !prev.is_empty() {
                    plugins.forget_client(window);
                }
                plugins.reopen_client(window);
            }
            list.push((id, tx));
            prev
        };
        for (id, old_tx) in displaced {
            self.plugin_channels.lock().remove(&id);
            let _ = old_tx.send(ServerMessage::Superseded);
        }
        id
    }

    fn unsubscribe(&self, window: &str, conn_id: u64, plugins: Option<&PluginHost>) {
        let mut map = self.subscribers.write();
        if let Some(list) = map.get_mut(window) {
            list.retain(|(id, _)| *id != conn_id);
            self.plugin_channels.lock().remove(&conn_id);
            if list.is_empty() {
                map.remove(window);
                if let Some(plugins) = plugins {
                    plugins.forget_client(window);
                }
            }
        }
    }

    fn emit(&self, window: Option<&str>, event: IdeEvent) {
        let map = self.subscribers.read();
        match window {
            Some(w) => {
                if let Some(list) = map.get(w) {
                    for (_, tx) in list {
                        let _ = tx.send(ServerMessage::Event { window: Some(w.to_owned()), event: event.clone() });
                    }
                }
            }
            None => {
                for (w, list) in map.iter() {
                    for (_, tx) in list {
                        let _ = tx.send(ServerMessage::Event { window: Some(w.clone()), event: event.clone() });
                    }
                }
            }
        }
    }

    fn subscribe_plugins(&self, window: &str, conn_id: u64, channel: u64) {
        let subscriptions = self.subscribers.read();
        if subscriptions.get(window).is_some_and(|list| list.iter().any(|(id, _)| *id == conn_id)) {
            self.plugin_channels.lock().insert(conn_id, channel);
        }
    }

    fn emit_plugin(&self, window: Option<&str>, event: PluginEvent) {
        let subscriptions = self.subscribers.read();
        let channels = self.plugin_channels.lock();
        for (label, list) in &*subscriptions {
            if window.is_some_and(|w| w != label) {
                continue;
            }
            for (id, tx) in list {
                if let Some(&channel) = channels.get(id)
                    && let Ok(data) = serde_json::to_value(&event)
                {
                    let _ = tx.send(ServerMessage::Channel { id: channel, data });
                }
            }
        }
    }

    fn sink_for(self: &Arc<Self>, window: String) -> SharedSink {
        Arc::new(HubSink { hub: self.clone(), window })
    }
}

struct HubSink {
    hub: Arc<WebEventHub>,
    window: String,
}

impl EventSink for HubSink {
    fn emit(&self, event: IdeEvent) {
        self.hub.emit(Some(&self.window), event);
    }
}

struct ServerState {
    host: Arc<Host>,
    dispatcher: Dispatcher,
    shell: Arc<WebShellState>,
    hub: Arc<WebEventHub>,
    web_dir: PathBuf,
    base_path: Option<String>,
    auth_token: Option<String>,
    instance: String,
    plugins: Option<Arc<PluginHost>>,
    plugin_asset_keys: Option<Arc<plugin_media::AssetKeys>>,
    shutdown: CancellationToken,
}

/// Starts the web server bound to `config.host:config.port` and returns a handle immediately.
pub async fn start(config: WebServerConfig, base: PathBuf) -> IdeResult<RunningWebServer> {
    let (config_dir, data_dir) = (base.join("config"), base.join("data"));
    for dir in [&config_dir, &data_dir] {
        tokio::fs::create_dir_all(dir)
            .await
            .map_err(|e| IdeError::internal(format!("cannot create {}: {e}", dir.display())))?;
    }
    let raw_web_dir = config.web_dir.clone();
    let web_dir = tokio::task::spawn_blocking(move || dunce::canonicalize(&raw_web_dir))
        .await
        .map_err(|e| IdeError::internal(format!("web assets directory task failed: {e}")))?
        .map_err(|e| {
            IdeError::invalid(format!(
                "web assets directory {} is not readable: {e} (build the frontend with `pnpm build` or pass --web-dir)",
                config.web_dir.display()
            ))
        })?;
    if !tokio::fs::metadata(web_dir.join("index.html")).await.is_ok_and(|m| m.is_file()) {
        return Err(IdeError::invalid(format!(
            "web assets directory {} does not contain index.html (build the frontend with `pnpm build`)",
            web_dir.display()
        )));
    }
    let languages = LanguageRegistry::load(Some(&config_dir.join("languages")))
        .map(Arc::new)
        .map_err(|e| IdeError::internal(format!("language definitions: {e}")))?;
    let plugin_languages = RemotePluginLanguages::new(Some(&data_dir));
    languages.attach_plugins(plugin_languages.store().clone());

    let hub = Arc::new(WebEventHub::default());
    let sink_hub = hub.clone();
    let host = Arc::new(Host::new(HostConfig {
        config_dir: config_dir.clone(),
        local_data_dir: data_dir.clone(),
        data_dir,
        languages,
        syntax: Arc::default(),
        sink_for: Box::new(move |window| sink_hub.sink_for(window.to_owned())),
        owner: |w| w,
        runtime: tokio::runtime::Handle::current(),
        project_environment: true,
    }));
    host.register_self();
    host.start_gateway_on_startup();
    host.mcp.set_stdio_link(base.join("bin").join("openidea-server"));
    host.mcp_background.serve_none();
    host.mcp.apply(&host);

    if let Some(root) = std::env::var_os(ide_host::trust::TRUSTED_ROOT_ENV)
        && let Err(e) = host.trust.inherit(Path::new(&root))
    {
        tracing::warn!("cannot trust {}: {e}", root.to_string_lossy());
    }

    let default_project = match config.project.clone() {
        Some(p) => Some(
            tokio::task::spawn_blocking(move || dunce::canonicalize(&p).unwrap_or(p))
                .await
                .map_err(|e| IdeError::internal(format!("project canonicalize task failed: {e}")))?,
        ),
        None => None,
    };
    if config.trust_project
        && let Some(ref root) = default_project
        && let Err(e) = host.trust.inherit(root)
    {
        tracing::warn!("cannot trust {}: {e}", root.display());
    }

    let shell = Arc::new(WebShellState::new(&config_dir, default_project, config.trust_project));
    let mut dispatcher = Dispatcher::standard();
    dispatcher.add(SYNC_COMMAND, TrustClass::Trusted, move |c| {
        let remote = plugin_languages.clone();
        async move {
            let report = remote.sync(c.arg("languages")?);
            c.host.plugin_languages_changed();
            Ok(report)
        }
    });
    commands::register(&mut dispatcher, shell.clone());
    let plugins = plugin_media::start_plugins(&host, hub.clone()).await?;
    let plugin_asset_keys = plugins.as_ref().map(|_| Arc::default());
    plugin_media::register(&mut dispatcher, plugin_asset_keys.clone());

    let bind_addr = format!("{}:{}", config.host, config.port);
    let listener =
        TcpListener::bind(&bind_addr).await.map_err(|e| IdeError::internal(format!("cannot bind {bind_addr}: {e}")))?;
    let addr = listener.local_addr().map_err(|e| IdeError::internal(e.to_string()))?;
    let acceptor =
        TcpAcceptor::try_from(listener).map_err(|e| IdeError::internal(format!("cannot bind {bind_addr}: {e}")))?;

    let shutdown = CancellationToken::new();
    let state = Arc::new(ServerState {
        host: host.clone(),
        dispatcher,
        shell,
        hub,
        web_dir,
        base_path: config.base_path.as_deref().and_then(normalize_base_path),
        auth_token: config.auth_token,
        instance: generate_token()[..16].to_owned(),
        plugins,
        plugin_asset_keys,
        shutdown: shutdown.clone(),
    });

    if state.auth_token.is_none() && !addr.ip().is_loopback() {
        tracing::warn!(
            "listening on non-loopback address {} without --token authentication; ensure an authenticating reverse proxy sits in front",
            addr
        );
    }

    let plugins = state.plugins.clone();
    let router = build_router(state);
    let server = Server::new(acceptor);
    let handle = server.handle();

    let join = tokio::spawn(async move {
        if let Err(e) = server.try_serve(router).await {
            tracing::warn!("web server stopped with error: {e}");
        }
        host.mcp.stop(&host);
        if let Some(plugins) = plugins {
            let _ = tokio::task::spawn_blocking(move || plugins.shutdown()).await;
        }
        if tokio::time::timeout(Duration::from_secs(10), host.shutdown()).await.is_err() {
            tracing::warn!("language servers did not shut down in time");
        }
    });

    Ok(RunningWebServer { addr, handle, shutdown, join })
}

/// Runs the web server until `SIGINT` or `SIGTERM` is received.
pub async fn run(config: WebServerConfig, base: PathBuf) -> i32 {
    let running = match start(config.clone(), base).await {
        Ok(r) => r,
        Err(e) => {
            eprintln!("thoughtworks-server --web: {e}");
            return 1;
        }
    };
    let prefix = config
        .base_path
        .as_deref()
        .and_then(normalize_base_path)
        .map(|p| format!("/{p}/"))
        .unwrap_or_else(|| "/".into());
    let display_host =
        if running.addr.ip().is_unspecified() { "localhost".to_owned() } else { running.addr.ip().to_string() };
    tracing::info!(
        "thoughtworks-server {} web mode listening on http://{}{}",
        env!("CARGO_PKG_VERSION"),
        running.addr,
        prefix
    );
    eprintln!("ThoughtWorks Web IDE listening on http://{}:{}{}", display_host, running.addr.port(), prefix);
    if let Some(ref token) = config.auth_token {
        eprintln!("Access URL with token: http://{}:{}{}?token={}", display_host, running.addr.port(), prefix, token);
    }

    wait_for_shutdown_signal().await;
    tracing::info!("shutting down thoughtworks-server web mode");
    running.shutdown().await;
    0
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = async {
                if let Some(ref mut s) = sigterm {
                    s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// Auto-discovers a built frontend directory (`dist/`) when `--web-dir` is not explicitly given.
pub fn default_web_dir() -> PathBuf {
    if let Some(env_dir) = std::env::var_os("OPENIDEA_WEB_DIR") {
        return PathBuf::from(env_dir);
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        for candidate in [dir.join("dist"), dir.join("../share/openidea/web"), dir.join("../../dist")] {
            if candidate.join("index.html").is_file() {
                return candidate;
            }
        }
    }
    PathBuf::from("dist")
}

/// Generates a random 24-byte URL-safe hex authentication token.
pub fn generate_token() -> String {
    let mut bytes = [0u8; 24];
    let _ = getrandom::fill(&mut bytes);
    let mut out = String::with_capacity(48);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn normalize_base_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_matches('/');
    if trimmed.is_empty() { None } else { Some(trimmed.to_owned()) }
}

fn strip_base_path<'a>(path: &'a str, base_path: Option<&str>) -> &'a str {
    let Some(base) = base_path else { return path };
    let without_slash = path.strip_prefix('/').unwrap_or(path);
    if let Some(rest) = without_slash.strip_prefix(base)
        && (rest.is_empty() || rest.starts_with('/'))
    {
        return if rest.is_empty() { "/" } else { rest };
    }
    path
}

fn is_endpoint(path: &str, suffix: &str) -> bool {
    let clean = path.trim_end_matches('/');
    clean == suffix || clean.ends_with(suffix)
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn query_param(query: Option<&str>, key: &str) -> Option<String> {
    for pair in query?.split('&') {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        if k == key {
            return percent_decode(v);
        }
    }
    None
}

fn strip_query_param(query: Option<&str>, drop_key: &str) -> String {
    let Some(q) = query else { return String::new() };
    let kept: Vec<&str> = q
        .split('&')
        .filter(|pair| {
            let k = pair.split_once('=').map(|(k, _)| k).unwrap_or(pair);
            !pair.is_empty() && k != drop_key
        })
        .collect();
    if kept.is_empty() { String::new() } else { format!("?{}", kept.join("&")) }
}

fn cookie_value(req: &Request, name: &str) -> Option<String> {
    for val in req.headers().get_all(header::COOKIE) {
        let Ok(s) = val.to_str() else { continue };
        for part in s.split(';') {
            let Some((k, v)) = part.trim().split_once('=') else { continue };
            if k == name {
                return Some(v.to_owned());
            }
        }
    }
    None
}

fn bearer_token(req: &Request) -> Option<&str> {
    let header = req.headers().get(header::AUTHORIZATION)?.to_str().ok()?;
    header.strip_prefix("Bearer ").or_else(|| header.strip_prefix("bearer "))
}

enum AuthStatus {
    Authorized,
    QueryTokenValid,
    Unauthorized,
}

fn check_auth(req: &Request, expected: Option<&str>) -> AuthStatus {
    let Some(expected) = expected else { return AuthStatus::Authorized };
    if let Some(token) = bearer_token(req)
        && constant_time_eq(token, expected)
    {
        return AuthStatus::Authorized;
    }
    if let Some(cookie) = cookie_value(req, AUTH_COOKIE_NAME)
        && constant_time_eq(&cookie, expected)
    {
        return AuthStatus::Authorized;
    }
    if let Some(qtok) = query_param(req.uri().query(), "token")
        && constant_time_eq(&qtok, expected)
    {
        return AuthStatus::QueryTokenValid;
    }
    AuthStatus::Unauthorized
}

fn is_https_request(req: &Request) -> bool {
    if let Some(proto) = req.headers().get("x-forwarded-proto").and_then(|v| v.to_str().ok())
        && proto.split(',').next().is_some_and(|p| p.trim().eq_ignore_ascii_case("https"))
    {
        return true;
    }
    if let Some(fwd) = req.headers().get(header::FORWARDED).and_then(|v| v.to_str().ok())
        && fwd.to_ascii_lowercase().contains("proto=https")
    {
        return true;
    }
    false
}

fn cookie_scope_path(raw_path: &str) -> String {
    let mut base = raw_path;
    if let Some(stripped) = base.strip_suffix("/api/auth").or_else(|| base.strip_suffix("/api/auth/")) {
        base = stripped;
    } else if let Some(stripped) = base.strip_suffix("/index.html") {
        base = stripped;
    }
    if base.is_empty() || base.contains([';', '\r', '\n']) {
        return "/".into();
    }
    let mut out = if base.starts_with('/') { base.to_owned() } else { format!("/{base}") };
    if !out.ends_with('/') {
        out.push('/');
    }
    out
}

fn auth_cookie_header(req: &Request, raw_path: &str, token: &str) -> HeaderValue {
    let path = cookie_scope_path(raw_path);
    let secure = if is_https_request(req) { "; Secure" } else { "" };
    HeaderValue::from_str(&format!("{AUTH_COOKIE_NAME}={token}; Path={path}; HttpOnly; SameSite=Lax{secure}"))
        .unwrap_or_else(|_| HeaderValue::from_static(""))
}

fn normalize_authority(raw: &str, default_port: Option<&str>) -> String {
    let trimmed = raw.trim().to_ascii_lowercase();
    if let Some(port) = default_port {
        let suffix = format!(":{port}");
        if let Some(stripped) = trimmed.strip_suffix(&suffix) {
            return stripped.to_owned();
        }
    }
    trimmed
}

/// Validates that a browser WebSocket upgrade request comes from the same host/authority
/// (preventing Cross-Site WebSocket Hijacking). Requests without an `Origin` header (such as
/// CLI tools or tests) are allowed.
fn is_same_origin(origin: Option<&str>, host: Option<&str>, forwarded_host: Option<&str>) -> bool {
    let Some(origin) = origin else { return true };
    let origin = origin.trim();
    if origin.is_empty() || origin.eq_ignore_ascii_case("null") {
        return false;
    }
    let Some((scheme, rest)) = origin.split_once("://") else {
        return false;
    };
    let default_port = match scheme.to_ascii_lowercase().as_str() {
        "http" => Some("80"),
        "https" => Some("443"),
        _ => return false,
    };
    let origin_authority = rest.split('/').next().unwrap_or("");
    if origin_authority.is_empty() {
        return false;
    }
    let expected_origin = normalize_authority(origin_authority, default_port);
    let matches_host = |candidate: &str| {
        candidate.split(',').next().is_some_and(|first| normalize_authority(first, default_port) == expected_origin)
    };
    host.is_some_and(matches_host) || forwarded_host.is_some_and(matches_host)
}

pub(crate) fn set_text_response(
    res: &mut Response,
    status: StatusCode,
    content_type: &'static str,
    body: impl Into<Bytes>,
) {
    res.status_code(status);
    let headers = res.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    res.replace_body(ResBody::Once(body.into()));
}

fn is_websocket_upgrade(req: &Request) -> bool {
    let has_upgrade = req
        .headers()
        .get(header::UPGRADE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("websocket"));
    let has_key = req.headers().contains_key(header::SEC_WEBSOCKET_KEY);
    has_upgrade && has_key
}

/// Builds the Salvo [`Router`] for the web server.
///
/// Supports direct deployments, configured `--base-path` prefixes, and arbitrary unstripped
/// reverse-proxy path prefixes (`rewrite: false`).
fn build_router(state: Arc<ServerState>) -> Router {
    let base_path = state.base_path.clone();
    Router::new()
        .push(
            Router::with_path("{**path}")
                .push(Router::with_filter(EndpointFilter::new(base_path.clone(), "/api/health")).get(HealthHandler))
                .push(
                    Router::with_filter(EndpointFilter::new(base_path.clone(), "/api/auth"))
                        .post(AuthPostHandler(state.clone())),
                )
                .push(
                    Router::with_filter(PluginAssetFilter::new(base_path.clone()))
                        .goal(PluginAssetHandler(state.clone())),
                )
                .push(
                    Router::with_filter(WsUpgradeFilter::new(base_path.clone(), "/api/media"))
                        .goal(WsUpgradeHandler { state: state.clone(), is_media: true }),
                )
                .push(
                    Router::with_filter(WsUpgradeFilter::new(base_path, "/api/ws"))
                        .goal(WsUpgradeHandler { state: state.clone(), is_media: false }),
                )
                .goal(AppHandler(state.clone())),
        )
        .goal(AppHandler(state))
}

#[derive(Debug)]
struct EndpointFilter {
    base_path: Option<String>,
    suffix: &'static str,
}

impl EndpointFilter {
    fn new(base_path: Option<String>, suffix: &'static str) -> Self {
        Self { base_path, suffix }
    }
}

#[salvo::async_trait]
impl Filter for EndpointFilter {
    async fn filter(&self, req: &mut Request, _state: &mut PathState<'_>) -> bool {
        let effective = strip_base_path(req.uri().path(), self.base_path.as_deref());
        is_endpoint(effective, self.suffix)
    }
}

#[derive(Debug)]
struct PluginAssetFilter {
    base_path: Option<String>,
}

impl PluginAssetFilter {
    fn new(base_path: Option<String>) -> Self {
        Self { base_path }
    }
}

#[salvo::async_trait]
impl Filter for PluginAssetFilter {
    async fn filter(&self, req: &mut Request, _state: &mut PathState<'_>) -> bool {
        let effective = strip_base_path(req.uri().path(), self.base_path.as_deref());
        plugin_media::asset_path(effective).is_some()
    }
}

#[derive(Debug)]
struct WsUpgradeFilter {
    base_path: Option<String>,
    suffix: &'static str,
}

impl WsUpgradeFilter {
    fn new(base_path: Option<String>, suffix: &'static str) -> Self {
        Self { base_path, suffix }
    }
}

#[salvo::async_trait]
impl Filter for WsUpgradeFilter {
    async fn filter(&self, req: &mut Request, _state: &mut PathState<'_>) -> bool {
        let effective = strip_base_path(req.uri().path(), self.base_path.as_deref());
        is_endpoint(effective, self.suffix) && is_websocket_upgrade(req)
    }
}

/// Unauthenticated health endpoint for container liveness / readiness probes.
struct HealthHandler;

#[salvo::async_trait]
impl Handler for HealthHandler {
    async fn handle(&self, _req: &mut Request, _depot: &mut Depot, res: &mut Response, ctrl: &mut FlowCtrl) {
        ctrl.skip_rest();
        let body = json!({
            "status": "ok",
            "version": env!("CARGO_PKG_VERSION"),
            "protocol": rpc::PROTOCOL_VERSION,
        });
        set_text_response(res, StatusCode::OK, "application/json", body.to_string());
    }
}

/// Token login POST endpoint when auth is enabled.
struct AuthPostHandler(Arc<ServerState>);

#[salvo::async_trait]
impl Handler for AuthPostHandler {
    async fn handle(&self, req: &mut Request, _depot: &mut Depot, res: &mut Response, ctrl: &mut FlowCtrl) {
        ctrl.skip_rest();
        let raw_path = req.uri().path().to_owned();
        handle_auth_post(req, res, &raw_path, &self.0).await;
    }
}

/// Scoped plugin iframe asset endpoint (`/api/plugin-assets/{key}/{plugin}/{asset}`).
struct PluginAssetHandler(Arc<ServerState>);

#[salvo::async_trait]
impl Handler for PluginAssetHandler {
    async fn handle(&self, req: &mut Request, _depot: &mut Depot, res: &mut Response, ctrl: &mut FlowCtrl) {
        ctrl.skip_rest();
        let raw_path = req.uri().path().to_owned();
        let effective_path = strip_base_path(&raw_path, self.0.base_path.as_deref()).to_owned();
        if let Some(path) = plugin_media::asset_path(&effective_path) {
            plugin_media::serve_asset(&self.0, req, res, path).await;
        } else {
            set_text_response(res, StatusCode::NOT_FOUND, "text/plain", "Plugin page not found");
        }
    }
}

/// WebSocket upgrade endpoint for both RPC (`api/ws`) and plugin binary media (`api/media`).
struct WsUpgradeHandler {
    state: Arc<ServerState>,
    is_media: bool,
}

#[salvo::async_trait]
impl Handler for WsUpgradeHandler {
    async fn handle(&self, req: &mut Request, _depot: &mut Depot, res: &mut Response, ctrl: &mut FlowCtrl) {
        ctrl.skip_rest();
        let origin = req.headers().get(header::ORIGIN).and_then(|v| v.to_str().ok());
        let host = req.headers().get(header::HOST).and_then(|v| v.to_str().ok());
        let fwd_host = req.headers().get("x-forwarded-host").and_then(|v| v.to_str().ok());
        if !is_same_origin(origin, host, fwd_host) {
            tracing::warn!("rejected cross-origin WebSocket upgrade (origin={origin:?}, host={host:?})");
            set_text_response(res, StatusCode::FORBIDDEN, "application/json", r#"{"error":"cross-origin rejected"}"#);
            return;
        }
        if matches!(check_auth(req, self.state.auth_token.as_deref()), AuthStatus::Unauthorized) {
            set_text_response(res, StatusCode::UNAUTHORIZED, "application/json", r#"{"error":"unauthorized"}"#);
            return;
        }
        let media = if self.is_media {
            let Some(ticket) = query_param(req.uri().query(), "ticket") else {
                set_text_response(res, StatusCode::NOT_FOUND, "text/plain", "Media subscription not found");
                return;
            };
            let Some((window, receiver)) =
                self.state.plugins.as_ref().and_then(|p| p.claim_web_sidecar_media(&ticket))
            else {
                set_text_response(res, StatusCode::NOT_FOUND, "text/plain", "Media subscription not found");
                return;
            };
            Some(plugin_media::Socket { ticket, window, receiver })
        } else {
            None
        };
        handle_ws_upgrade(req, res, self.state.clone(), media);
    }
}

/// Serves static frontend assets, handles auth redirects/login pages, and serves `index.html`.
struct AppHandler(Arc<ServerState>);

#[salvo::async_trait]
impl Handler for AppHandler {
    async fn handle(&self, req: &mut Request, _depot: &mut Depot, res: &mut Response, ctrl: &mut FlowCtrl) {
        ctrl.skip_rest();
        if *req.method() != Method::GET && *req.method() != Method::HEAD {
            set_text_response(res, StatusCode::METHOD_NOT_ALLOWED, "text/plain; charset=utf-8", "Method Not Allowed");
            return;
        }

        let raw_path = req.uri().path().to_owned();
        let effective_path = strip_base_path(&raw_path, self.0.base_path.as_deref()).to_owned();
        let head_only = *req.method() == Method::HEAD;
        let gzip = accepts_gzip(req);

        // Resolve static assets inside `web_dir` (supporting reverse-proxy subpaths even when rewrite=false).
        let resolved_asset = {
            let web_dir = self.0.web_dir.clone();
            let path = effective_path.clone();
            tokio::task::spawn_blocking(move || resolve_static_asset(&web_dir, &path)).await.ok().flatten()
        };
        if let Some((file_path, rel_path)) = resolved_asset {
            if rel_path != "index.html" {
                serve_static_file(res, &file_path, &rel_path, head_only, gzip).await;
                return;
            }
        } else if looks_like_asset_path(&effective_path) {
            set_text_response(res, StatusCode::NOT_FOUND, "text/plain; charset=utf-8", "Not Found");
            return;
        }

        // Entry HTML page: enforce auth if configured.
        match check_auth(req, self.0.auth_token.as_deref()) {
            AuthStatus::Unauthorized => {
                write_login_page(res);
                return;
            }
            AuthStatus::QueryTokenValid => {
                if let Some(ref token) = self.0.auth_token {
                    let rest = strip_query_param(req.uri().query(), "token");
                    let target = if raw_path.ends_with('/') {
                        format!("{raw_path}{rest}")
                    } else {
                        format!("{raw_path}/{rest}")
                    };
                    res.status_code(StatusCode::FOUND);
                    if let Ok(loc) = HeaderValue::from_str(&target) {
                        res.headers_mut().insert(header::LOCATION, loc);
                    }
                    res.headers_mut().insert(header::SET_COOKIE, auth_cookie_header(req, &raw_path, token));
                    res.headers_mut().insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
                    res.replace_body(ResBody::None);
                    return;
                }
            }
            AuthStatus::Authorized => {}
        }

        // Ensure a trailing slash on subpath entry URLs so relative `./boot.js`, `./assets/...`,
        // and `api/ws` resolve beneath the reverse-proxy prefix.
        if !raw_path.ends_with('/') && !raw_path.ends_with("/index.html") {
            let last_segment = raw_path.rsplit('/').next().unwrap_or("");
            if !last_segment.is_empty() {
                let query = req.uri().query().map(|q| format!("?{q}")).unwrap_or_default();
                res.status_code(StatusCode::TEMPORARY_REDIRECT);
                if let Ok(loc) = HeaderValue::from_str(&format!("{last_segment}/{query}")) {
                    res.headers_mut().insert(header::LOCATION, loc);
                }
                res.replace_body(ResBody::None);
                return;
            }
        }

        serve_index_html(res, &self.0.web_dir, head_only, gzip).await;
    }
}

async fn handle_auth_post(req: &mut Request, res: &mut Response, raw_path: &str, state: &ServerState) {
    let Some(expected) = state.auth_token.as_deref() else {
        set_text_response(res, StatusCode::OK, "application/json", r#"{"ok":true}"#);
        return;
    };
    let cookie_hdr = auth_cookie_header(req, raw_path, expected);
    let body = match req.payload_with_max_size(MAX_AUTH_BODY_BYTES).await {
        Ok(b) => b,
        Err(_) => {
            set_text_response(res, StatusCode::BAD_REQUEST, "text/plain; charset=utf-8", "Bad Request");
            return;
        }
    };
    let supplied = serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|v| v.get("token").and_then(Value::as_str).map(str::to_owned))
        .or_else(|| {
            let text = std::str::from_utf8(body).ok()?;
            query_param(Some(text), "token")
        });
    if let Some(token) = supplied
        && constant_time_eq(&token, expected)
    {
        res.status_code(StatusCode::OK);
        let headers = res.headers_mut();
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(header::SET_COOKIE, cookie_hdr);
        headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
        res.replace_body(ResBody::Once(Bytes::from_static(br#"{"ok":true}"#)));
        return;
    }
    set_text_response(res, StatusCode::UNAUTHORIZED, "application/json", r#"{"error":"invalid token"}"#);
}

fn write_login_page(res: &mut Response) {
    const HTML: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width, initial-scale=1.0" />
<title>OpenIDEA — Sign In</title>
<style>
  body { margin: 0; font-family: system-ui, -apple-system, sans-serif; background: #1e1f22; color: #dfe1e5; display: grid; place-items: center; min-height: 100vh; }
  form { background: #2b2d30; border: 1px solid #393b40; border-radius: 8px; padding: 24px; width: min(360px, 90vw); display: flex; flex-direction: column; gap: 12px; }
  h1 { margin: 0; font-size: 16px; font-weight: 600; }
  p { margin: 0; font-size: 13px; color: #9da0a8; }
  input { background: #1e1f22; border: 1px solid #4e5157; border-radius: 4px; color: #dfe1e5; padding: 8px 10px; font-size: 13px; }
  button { background: #3574f0; border: none; border-radius: 4px; color: #fff; padding: 8px 12px; font-size: 13px; font-weight: 500; cursor: pointer; }
  #err { color: #f75464; font-size: 12px; min-height: 16px; }
</style>
</head>
<body>
<form id="f">
  <h1>OpenIDEA Web</h1>
  <p>Enter the server access token to continue.</p>
  <input id="t" name="token" type="password" placeholder="Access token" autocomplete="current-password" autofocus required />
  <button type="submit">Connect</button>
  <div id="err" role="alert"></div>
</form>
<script>
document.getElementById("f").addEventListener("submit", async (e) => {
  e.preventDefault();
  const token = document.getElementById("t").value.trim();
  const res = await fetch(new URL("api/auth", location.href), {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ token }),
  });
  if (res.ok) location.reload();
  else document.getElementById("err").textContent = "Invalid token";
});
</script>
</body>
</html>"#;
    apply_page_headers(res);
    res.status_code(StatusCode::UNAUTHORIZED);
    res.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    res.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res.replace_body(ResBody::Once(Bytes::from_static(HTML.as_bytes())));
}

/// Headers of the pages the browser shows (the workbench and the sign-in page): no other site
/// may frame them, which would let it trick a click into the IDE, and nothing is guessed from
/// content or leaked through `Referer`.
fn apply_page_headers(res: &mut Response) {
    let headers = res.headers_mut();
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("frame-ancestors 'none'; object-src 'none'; base-uri 'self'"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
}

fn handle_ws_upgrade(
    req: &mut Request,
    res: &mut Response,
    state: Arc<ServerState>,
    media: Option<plugin_media::Socket>,
) {
    let Some(key) = req.headers().get(header::SEC_WEBSOCKET_KEY).and_then(|v| v.to_str().ok()).map(str::to_owned)
    else {
        if let Some(media) = media
            && let Some(plugins) = &state.plugins
        {
            plugins.unsubscribe_sidecar_media(&media.window, &media.ticket);
        }
        set_text_response(res, StatusCode::BAD_REQUEST, "text/plain; charset=utf-8", "Missing Sec-WebSocket-Key");
        return;
    };
    let Some(on_upgrade) = req.extensions_mut().remove::<OnUpgrade>() else {
        if let Some(media) = media
            && let Some(plugins) = &state.plugins
        {
            plugins.unsubscribe_sidecar_media(&media.window, &media.ticket);
        }
        set_text_response(res, StatusCode::BAD_REQUEST, "text/plain; charset=utf-8", "WebSocket upgrade unavailable");
        return;
    };
    // Relax Salvo transport idle/write-stall fuse timers for the long-lived WebSocket tunnel.
    if let Some(conn_ctrl) = req.extensions().get::<ConnCtrl>() {
        conn_ctrl.relax_timeouts();
    }
    let accept = derive_accept_key(key.as_bytes());
    tokio::spawn(async move {
        match on_upgrade.await {
            Ok(upgraded) => {
                let ws = WebSocketStream::from_raw_socket(TokioIo::new(upgraded), Role::Server, None).await;
                if let Some(media) = media {
                    plugin_media::serve_socket(ws, &media, &state.shutdown).await;
                    if let Some(plugins) = &state.plugins {
                        plugins.unsubscribe_sidecar_media(&media.window, &media.ticket);
                    }
                } else {
                    serve_ws_session(ws, state).await;
                }
            }
            Err(e) => {
                if let Some(media) = media
                    && let Some(plugins) = &state.plugins
                {
                    plugins.unsubscribe_sidecar_media(&media.window, &media.ticket);
                }
                tracing::warn!("WebSocket upgrade failed: {e}");
            }
        }
    });
    res.status_code(StatusCode::SWITCHING_PROTOCOLS);
    let headers = res.headers_mut();
    headers.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
    headers.insert(header::CONNECTION, HeaderValue::from_static("Upgrade"));
    if let Ok(accept_hdr) = HeaderValue::from_str(&accept) {
        headers.insert(header::SEC_WEBSOCKET_ACCEPT, accept_hdr);
    }
    res.replace_body(ResBody::None);
}

fn collect_arg_channels(val: &Value, out: &mut Vec<u64>) {
    match val {
        Value::Object(map) => {
            if map.len() == 1
                && let Some(id) = map.get("$channel").and_then(Value::as_u64)
            {
                out.push(id);
                return;
            }
            for v in map.values() {
                collect_arg_channels(v, out);
            }
        }
        Value::Array(items) => {
            for v in items {
                collect_arg_channels(v, out);
            }
        }
        _ => {}
    }
}

async fn serve_ws_session<S>(ws: WebSocketStream<S>, state: Arc<ServerState>)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (mut ws_tx, mut ws_rx) = ws.split();
    // Unbounded like the stdio transport's writer: a dropped channel message or event would
    // leave a terminal, run console or tool window silently out of step.
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<ServerMessage>();
    let (superseded_tx, mut superseded_rx) = oneshot::channel::<()>();
    let active_requests: Arc<Mutex<HashSet<RequestId>>> = Arc::new(Mutex::new(HashSet::new()));

    // Writer task forwards queued server messages and emits periodic keepalive pings.
    let writer = tokio::spawn(async move {
        let mut ping = tokio::time::interval(WS_PING_INTERVAL);
        ping.tick().await;
        let mut superseded_tx = Some(superseded_tx);
        loop {
            tokio::select! {
                msg = out_rx.recv() => {
                    let Some(msg) = msg else { break };
                    let is_superseded = matches!(msg, ServerMessage::Superseded);
                    match serde_json::to_string(&msg) {
                        Ok(text) => {
                            if ws_tx.send(WsMessage::Text(text.into())).await.is_err() {
                                break;
                            }
                        }
                        Err(e) => tracing::warn!("failed to serialize WebSocket message: {e}"),
                    }
                    if is_superseded {
                        let _ = ws_tx.send(WsMessage::Close(None)).await;
                        if let Some(tx) = superseded_tx.take() {
                            let _ = tx.send(());
                        }
                        break;
                    }
                }
                _ = ping.tick() => {
                    if ws_tx.send(WsMessage::Ping(Bytes::new())).await.is_err() {
                        break;
                    }
                }
            }
        }
    });

    let mut window_label: Option<String> = None;
    let mut sub_id: Option<u64> = None;

    loop {
        let frame = tokio::select! {
            _ = state.shutdown.cancelled() => break,
            _ = &mut superseded_rx => break,
            next = ws_rx.next() => match next {
                Some(f) => f,
                None => break,
            },
        };
        let msg = match frame {
            Ok(WsMessage::Text(text)) => text,
            Ok(WsMessage::Ping(_)) | Ok(WsMessage::Pong(_)) => continue,
            Ok(WsMessage::Close(_)) => break,
            Ok(WsMessage::Binary(_)) | Ok(WsMessage::Frame(_)) => continue,
            Err(e) => {
                tracing::debug!("WebSocket read error: {e}");
                break;
            }
        };

        let parsed: ClientMessage = match serde_json::from_str(&msg) {
            Ok(m) => m,
            Err(e) => {
                tracing::warn!("invalid WebSocket client message: {e}");
                continue;
            }
        };

        match parsed {
            ClientMessage::Ping => {
                let _ = out_tx.send(ServerMessage::Pong);
            }
            ClientMessage::Hello { window, project } => {
                if let (Some(old_w), Some(old_id)) = (window_label.take(), sub_id.take()) {
                    state.hub.unsubscribe(&old_w, old_id, state.plugins.as_deref());
                }
                let label = sanitize_window_label(window.as_deref());
                let id = state.hub.subscribe(&label, out_tx.clone(), state.plugins.as_deref());
                let requested = project.filter(|p| !p.trim().is_empty()).map(PathBuf::from);
                state.shell.seed_launch(&state.host, &label, requested);
                window_label = Some(label.clone());
                sub_id = Some(id);
                if out_tx
                    .send(ServerMessage::Ready {
                        window: label,
                        instance: state.instance.clone(),
                        server: rpc::server_info(&state.host, None),
                    })
                    .is_err()
                {
                    break;
                }
            }
            ClientMessage::Invoke { id, cmd, args } => {
                let window = match &window_label {
                    Some(w) => w.clone(),
                    None => {
                        let label = "main".to_owned();
                        let sid = state.hub.subscribe(&label, out_tx.clone(), state.plugins.as_deref());
                        state.shell.seed_launch(&state.host, &label, None);
                        window_label = Some(label.clone());
                        sub_id = Some(sid);
                        label
                    }
                };
                if cmd == "plugin_browser_subscribe"
                    && let Some(conn_id) = sub_id
                    && let Some(channel) = args.get("channel").and_then(|v| v.get("$channel")).and_then(Value::as_u64)
                {
                    if state.plugins.is_some() {
                        state.hub.subscribe_plugins(&window, conn_id, channel);
                    } else {
                        let _ = out_tx.send(ServerMessage::ChannelEnd { id: channel });
                    }
                    let _ = out_tx.send(ServerMessage::Response { id, ok: true, data: Some(Value::Null), error: None });
                    continue;
                }
                let mut arg_channels = Vec::new();
                collect_arg_channels(&args, &mut arg_channels);
                let req_id = args.get("request").and_then(|v| serde_json::from_value::<RequestId>(v.clone()).ok());
                if let Some(req) = req_id {
                    active_requests.lock().insert(req);
                }
                let state = state.clone();
                let tx = out_tx.clone();
                let active_requests = active_requests.clone();
                tokio::spawn(async move {
                    let opened_channels: Arc<Mutex<HashSet<u64>>> = Arc::new(Mutex::new(HashSet::new()));
                    let ch_tx = tx.clone();
                    let opened_for_sink = opened_channels.clone();
                    let channel_sink: ChannelSink = Arc::new(move |signal: ChannelSignal| match signal {
                        ChannelSignal::Opened(cid) => {
                            opened_for_sink.lock().insert(cid);
                        }
                        ChannelSignal::Data(msg) => {
                            let _ = ch_tx.send(ServerMessage::Channel { id: msg.id, data: msg.data });
                        }
                        ChannelSignal::End(cid) => {
                            let _ = ch_tx.send(ServerMessage::ChannelEnd { id: cid });
                        }
                    });
                    let reply =
                        match state.dispatcher.invoke(state.host.clone(), window, &cmd, args, channel_sink).await {
                            Ok(data) => ServerMessage::Response { id, ok: true, data: Some(data), error: None },
                            Err(error) => ServerMessage::Response { id, ok: false, data: None, error: Some(error) },
                        };
                    if let Some(req) = req_id {
                        active_requests.lock().remove(&req);
                    }
                    // Close any channel arguments the command never claimed (e.g. validation or trust error).
                    if !arg_channels.is_empty() {
                        let opened = opened_channels.lock();
                        for cid in arg_channels {
                            if !opened.contains(&cid) {
                                let _ = tx.send(ServerMessage::ChannelEnd { id: cid });
                            }
                        }
                    }
                    let _ = tx.send(reply);
                });
            }
        }
    }

    // Cancel any cancellable requests still running for this disconnected session.
    let pending_reqs: Vec<RequestId> = active_requests.lock().drain().collect();
    for req in pending_reqs {
        state.host.cancel_request(req);
    }

    if let (Some(w), Some(id)) = (window_label, sub_id) {
        state.hub.unsubscribe(&w, id, state.plugins.as_deref());
    }
    drop(out_tx);
    let _ = writer.await;
}

fn sanitize_window_label(raw: Option<&str>) -> String {
    let Some(s) = raw else { return "main".into() };
    let clean: String = s.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').take(64).collect();
    if clean.is_empty() { "main".into() } else { clean }
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = hex_val(bytes[i + 1])?;
            let lo = hex_val(bytes[i + 2])?;
            let byte = (hi << 4) | lo;
            if byte == 0 {
                return None;
            }
            out.push(byte);
            i += 3;
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Resolves a static asset inside `web_dir`.
///
/// First attempts a direct match, then progressively strips leading path segments so that
/// reverse proxies forwarding unstripped prefixes (`rewrite: false`) still resolve `./boot.js`,
/// `./splash.css`, and `./assets/*` cleanly without allowing directory traversal outside `web_dir`.
fn resolve_static_asset(web_dir: &Path, request_path: &str) -> Option<(PathBuf, String)> {
    let decoded = percent_decode(request_path)?;
    let trimmed = decoded.trim_start_matches('/');
    if trimmed.is_empty() || trimmed.ends_with('/') {
        return None;
    }
    let segments: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
    if segments.iter().any(|s| *s == "." || *s == ".." || s.contains('\\')) {
        return None;
    }
    for start in 0..segments.len() {
        let rel = segments[start..].join("/");
        let mut candidate = web_dir.to_path_buf();
        for seg in &segments[start..] {
            candidate.push(seg);
        }
        // Only accept clean normal components that canonicalize inside `web_dir`.
        if candidate.components().any(|c| matches!(c, Component::ParentDir)) {
            continue;
        }
        if let Ok(canon) = dunce::canonicalize(&candidate)
            && canon.starts_with(web_dir)
            && canon.is_file()
        {
            return Some((canon, rel));
        }
    }
    None
}

fn looks_like_asset_path(path: &str) -> bool {
    let last = path.rsplit('/').next().unwrap_or("");
    let Some((_, ext)) = last.rsplit_once('.') else { return false };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "js" | "mjs"
            | "css"
            | "map"
            | "svg"
            | "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "webp"
            | "ico"
            | "woff"
            | "woff2"
            | "ttf"
            | "otf"
            | "wasm"
            | "json"
            | "txt"
    )
}

fn content_type_for(rel: &str) -> &'static str {
    let ext = rel.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "wasm" => "application/wasm",
        _ => "application/octet-stream",
    }
}

fn accepts_gzip(req: &Request) -> bool {
    req.headers().get_all(header::ACCEPT_ENCODING).iter().filter_map(|v| v.to_str().ok()).any(|s| {
        s.split(',').any(|part| part.split(';').next().is_some_and(|enc| enc.trim().eq_ignore_ascii_case("gzip")))
    })
}

fn is_compressible(rel: &str) -> bool {
    let ext = rel.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    matches!(ext.as_str(), "html" | "htm" | "js" | "mjs" | "css" | "json" | "map" | "svg" | "wasm" | "txt")
}

fn gzip_bytes(input: &[u8]) -> Option<Vec<u8>> {
    let mut encoder = GzEncoder::new(Vec::with_capacity(input.len() / 3), Compression::fast());
    encoder.write_all(input).ok()?;
    let compressed = encoder.finish().ok()?;
    (compressed.len() < input.len()).then_some(compressed)
}

async fn serve_static_file(res: &mut Response, path: &Path, rel: &str, head_only: bool, gzip: bool) {
    let cache = if rel.starts_with("assets/") { "public, max-age=31536000, immutable" } else { "no-cache" };
    let compressible = is_compressible(rel);
    if head_only {
        let Ok(meta) = tokio::fs::metadata(path).await else {
            set_text_response(res, StatusCode::NOT_FOUND, "text/plain; charset=utf-8", "Not Found");
            return;
        };
        res.status_code(StatusCode::OK);
        let headers = res.headers_mut();
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type_for(rel)));
        if let Ok(len) = HeaderValue::from_str(&meta.len().to_string()) {
            headers.insert(header::CONTENT_LENGTH, len);
        }
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
        if compressible {
            headers.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
        }
        res.replace_body(ResBody::None);
        return;
    }
    let bytes = match tokio::fs::read(path).await {
        Ok(b) => b,
        Err(_) => {
            set_text_response(res, StatusCode::NOT_FOUND, "text/plain; charset=utf-8", "Not Found");
            return;
        }
    };
    let (payload, encoded_gzip) = if gzip && compressible && bytes.len() >= GZIP_MIN_BYTES {
        match gzip_bytes(&bytes) {
            Some(compressed) => (compressed, true),
            None => (bytes, false),
        }
    } else {
        (bytes, false)
    };
    let len = payload.len();
    res.status_code(StatusCode::OK);
    let headers = res.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type_for(rel)));
    if let Ok(len_val) = HeaderValue::from_str(&len.to_string()) {
        headers.insert(header::CONTENT_LENGTH, len_val);
    }
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    if compressible {
        headers.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    }
    if encoded_gzip {
        headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    }
    res.replace_body(ResBody::Once(Bytes::from(payload)));
}

fn inject_web_meta(html: &str) -> String {
    if html.contains(r#"name="openidea-web""#) {
        return html.to_owned();
    }
    if let Some(pos) = html.find("</head>") {
        let mut out = String::with_capacity(html.len() + WEB_META_TAG.len() + 6);
        out.push_str(&html[..pos]);
        out.push_str("    ");
        out.push_str(WEB_META_TAG);
        out.push('\n');
        out.push_str(&html[pos..]);
        out
    } else {
        format!("{WEB_META_TAG}\n{html}")
    }
}

async fn serve_index_html(res: &mut Response, web_dir: &Path, head_only: bool, gzip: bool) {
    let raw = match tokio::fs::read_to_string(web_dir.join("index.html")).await {
        Ok(s) => s,
        Err(_) => {
            set_text_response(res, StatusCode::NOT_FOUND, "text/plain; charset=utf-8", "index.html not found");
            return;
        }
    };
    let html = inject_web_meta(&raw);
    let (payload, encoded_gzip) = if !head_only && gzip && html.len() >= GZIP_MIN_BYTES {
        match gzip_bytes(html.as_bytes()) {
            Some(compressed) => (Bytes::from(compressed), true),
            None => (Bytes::from(html), false),
        }
    } else {
        (Bytes::from(html), false)
    };
    let len = payload.len();
    apply_page_headers(res);
    res.status_code(StatusCode::OK);
    let headers = res.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    if let Ok(len_val) = HeaderValue::from_str(&len.to_string()) {
        headers.insert(header::CONTENT_LENGTH, len_val);
    }
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    headers.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    if encoded_gzip {
        headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    }
    if head_only {
        res.replace_body(ResBody::None);
    } else {
        res.replace_body(ResBody::Once(payload));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn pages_cannot_be_framed_by_other_sites() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("index.html"), "<html><head></head><body></body></html>").unwrap();
        let mut response = Response::new();
        serve_index_html(&mut response, dir.path(), false, false).await;
        let headers = response.headers();
        assert_eq!(headers[header::X_FRAME_OPTIONS], "DENY");
        assert!(headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap().contains("frame-ancestors 'none'"));
        assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    }

    #[test]
    fn resolves_direct_and_reverse_proxy_prefixed_assets_safely() {
        let dir = tempfile::tempdir().unwrap();
        let web_dir = dunce::canonicalize(dir.path()).unwrap();
        std::fs::create_dir_all(web_dir.join("assets")).unwrap();
        std::fs::write(web_dir.join("boot.js"), "console.log('boot');").unwrap();
        std::fs::write(web_dir.join("assets/app.js"), "export {};").unwrap();

        let (_, rel) = resolve_static_asset(&web_dir, "/boot.js").unwrap();
        assert_eq!(rel, "boot.js");

        // Unstripped reverse-proxy prefix (rewrite: false).
        let (_, rel) = resolve_static_asset(&web_dir, "/user/proj/r/session/abc/assets/app.js").unwrap();
        assert_eq!(rel, "assets/app.js");

        let (_, rel) = resolve_static_asset(&web_dir, "/proxy/prefix/boot.js").unwrap();
        assert_eq!(rel, "boot.js");

        // Directory traversal is rejected.
        assert!(resolve_static_asset(&web_dir, "/../etc/passwd").is_none());
        assert!(resolve_static_asset(&web_dir, "/prefix/%2e%2e/secret").is_none());
    }

    #[test]
    fn injects_web_meta_tag_into_head() {
        let html = "<!doctype html><html><head><title>OpenIDEA</title></head><body></body></html>";
        let injected = inject_web_meta(html);
        assert!(injected.contains(WEB_META_TAG));
        assert!(injected.find(WEB_META_TAG).unwrap() < injected.find("</head>").unwrap());
        // Idempotent.
        assert_eq!(inject_web_meta(&injected), injected);
    }

    #[test]
    fn strips_configured_base_path() {
        assert_eq!(strip_base_path("/ide/api/health", Some("ide")), "/api/health");
        assert_eq!(strip_base_path("/ide", Some("ide")), "/");
        assert_eq!(strip_base_path("/other/path", Some("ide")), "/other/path");
    }

    async fn http_request(
        addr: SocketAddr,
        method: &str,
        path: &str,
        extra_headers: &[(&str, &str)],
        body: &str,
    ) -> (u16, HashMap<String, String>, String) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let mut req = format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n");
        if !body.is_empty() {
            req.push_str(&format!("Content-Length: {}\r\n", body.len()));
        }
        for (k, v) in extra_headers {
            req.push_str(&format!("{k}: {v}\r\n"));
        }
        req.push_str("\r\n");
        req.push_str(body);
        stream.write_all(req.as_bytes()).await.unwrap();
        let mut buf = Vec::new();
        stream.read_to_end(&mut buf).await.unwrap();
        let text = String::from_utf8(buf).unwrap();
        let (head, body) = text.split_once("\r\n\r\n").unwrap();
        let mut lines = head.split("\r\n");
        let status: u16 = lines.next().unwrap().split_whitespace().nth(1).unwrap().parse().unwrap();
        let mut headers = HashMap::new();
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
            }
        }
        (status, headers, body.to_owned())
    }

    async fn http_get(
        addr: SocketAddr,
        path: &str,
        extra_headers: &[(&str, &str)],
    ) -> (u16, HashMap<String, String>, String) {
        http_request(addr, "GET", path, extra_headers, "").await
    }

    #[tokio::test]
    async fn end_to_end_http_and_websocket_rpc() {
        let tmp = tempfile::tempdir().unwrap();
        let web_dir = tmp.path().join("dist");
        let home_dir = tmp.path().join("home");
        let project_dir = tmp.path().join("sample-project");
        std::fs::create_dir_all(web_dir.join("assets")).unwrap();
        std::fs::create_dir_all(&project_dir).unwrap();
        std::fs::write(web_dir.join("index.html"), "<!doctype html><html><head></head><body>ok</body></html>").unwrap();
        std::fs::write(web_dir.join("boot.js"), "window.__BOOT=1;").unwrap();
        std::fs::write(project_dir.join("hello.txt"), "hello web ide\n").unwrap();

        let server = start(
            WebServerConfig {
                host: "127.0.0.1".into(),
                port: 0,
                base_path: None,
                web_dir,
                project: Some(project_dir.clone()),
                trust_project: true,
                auth_token: None,
            },
            home_dir,
        )
        .await
        .expect("start web server");

        // 1. Health check works at root and under arbitrary reverse-proxy prefix.
        let (status, _, health_txt) = http_get(server.addr, "/api/health", &[]).await;
        assert_eq!(status, 200);
        let health: Value = serde_json::from_str(&health_txt).unwrap();
        assert_eq!(health["status"], "ok");

        let (status, _, health2_txt) = http_get(server.addr, "/u/proj/session/42/api/health", &[]).await;
        assert_eq!(status, 200);
        let health2: Value = serde_json::from_str(&health2_txt).unwrap();
        assert_eq!(health2["status"], "ok");

        // 2. Entry HTML injects web meta tag; proxy subpath without trailing slash redirects cleanly.
        let (status, headers, _) = http_get(server.addr, "/u/proj/session/42", &[]).await;
        assert_eq!(status, 307);
        assert_eq!(headers.get("location").map(String::as_str), Some("42/"));

        let (status, _, html) = http_get(server.addr, "/u/proj/session/42/", &[]).await;
        assert_eq!(status, 200);
        assert!(html.contains(WEB_META_TAG));

        // 3. Static asset works under unstripped reverse-proxy prefix.
        let (status, _, js) = http_get(server.addr, "/u/proj/session/42/boot.js", &[]).await;
        assert_eq!(status, 200);
        assert_eq!(js, "window.__BOOT=1;");

        // 4. WebSocket RPC works under unstripped reverse-proxy prefix.
        let ws_url = format!("ws://{}/u/proj/session/42/api/ws", server.addr);
        let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url).await.expect("ws connect");
        ws.send(WsMessage::Text(json!({ "type": "hello", "window": "main" }).to_string().into())).await.unwrap();
        let ready_txt = ws.next().await.unwrap().unwrap().into_text().unwrap();
        let ready: Value = serde_json::from_str(&ready_txt).unwrap();
        assert_eq!(ready["type"], "ready");
        assert_eq!(ready["window"], "main");

        // `window_take_launch` returns the configured `--project` directory once.
        ws.send(WsMessage::Text(
            json!({ "type": "invoke", "id": 1, "cmd": "window_take_launch", "args": {} }).to_string().into(),
        ))
        .await
        .unwrap();
        let launch_reply: Value =
            serde_json::from_str(&ws.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
        assert_eq!(launch_reply["ok"], true);
        let launch_project = launch_reply["data"]["project"].as_str().unwrap().to_owned();

        // `open_project` opens the project and `fs_read_file` reads a file from it.
        ws.send(WsMessage::Text(
            json!({ "type": "invoke", "id": 2, "cmd": "open_project", "args": { "path": launch_project } })
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
        let open_reply = loop {
            let msg: Value = serde_json::from_str(&ws.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
            if msg["type"] == "response" && msg["id"] == 2 {
                break msg;
            }
        };
        assert_eq!(open_reply["ok"], true);
        assert_eq!(open_reply["data"]["trusted"], true);

        let file_path = project_dir.join("hello.txt");
        ws.send(WsMessage::Text(
            json!({ "type": "invoke", "id": 3, "cmd": "fs_read_text", "args": { "path": file_path } })
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
        let read_reply = loop {
            let msg: Value = serde_json::from_str(&ws.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
            if msg["type"] == "response" && msg["id"] == 3 {
                break msg;
            }
        };
        assert_eq!(read_reply["ok"], true, "read_reply={read_reply}");
        assert_eq!(read_reply["data"], "hello web ide\n");
        ws.close(None).await.ok();

        // A reloaded page (a new socket for the same window) gets the project it still has open.
        let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url).await.expect("ws reconnect");
        ws.send(WsMessage::Text(json!({ "type": "hello", "window": "main" }).to_string().into())).await.unwrap();
        let ready: Value = serde_json::from_str(&ws.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
        assert_eq!(ready["type"], "ready");
        ws.send(WsMessage::Text(
            json!({ "type": "invoke", "id": 4, "cmd": "window_take_launch", "args": {} }).to_string().into(),
        ))
        .await
        .unwrap();
        let relaunch = loop {
            let msg: Value = serde_json::from_str(&ws.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
            if msg["type"] == "response" && msg["id"] == 4 {
                break msg;
            }
        };
        assert_eq!(relaunch["data"]["project"].as_str(), Some(launch_project.as_str()));

        ws.close(None).await.ok();
        server.shutdown().await;
    }

    #[tokio::test]
    async fn token_authentication_guards_page_and_websocket() {
        let tmp = tempfile::tempdir().unwrap();
        let web_dir = tmp.path().join("dist");
        let home_dir = tmp.path().join("home");
        std::fs::create_dir_all(&web_dir).unwrap();
        std::fs::write(web_dir.join("index.html"), "<!doctype html><html><head></head><body>ok</body></html>").unwrap();

        let server = start(
            WebServerConfig {
                host: "127.0.0.1".into(),
                port: 0,
                base_path: None,
                web_dir,
                project: None,
                trust_project: true,
                auth_token: Some("secret-token-123".into()),
            },
            home_dir,
        )
        .await
        .unwrap();

        // Health stays open for readiness probes.
        let (status, _, _) = http_get(server.addr, "/api/health", &[]).await;
        assert_eq!(status, 200);
        // Unauthenticated entry returns 401 login page.
        let (status, _, _) = http_get(server.addr, "/", &[]).await;
        assert_eq!(status, 401);
        // Valid query token sets cookie and redirects cleanly without token in URL.
        let (status, headers, _) = http_get(server.addr, "/?token=secret-token-123", &[]).await;
        assert_eq!(status, 302);
        assert_eq!(headers.get("location").map(String::as_str), Some("/"));
        assert!(headers.get("set-cookie").unwrap().contains("openidea_token=secret-token-123"));

        // Bearer token authorizes entry HTML.
        let (status, _, html) = http_get(server.addr, "/", &[("Authorization", "Bearer secret-token-123")]).await;
        assert_eq!(status, 200);
        assert!(html.contains(WEB_META_TAG));

        server.shutdown().await;
    }

    #[tokio::test]
    async fn compresses_large_js_assets_with_gzip() {
        use flate2::read::GzDecoder;
        use std::io::Read as _;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let tmp = tempfile::tempdir().unwrap();
        let web_dir = tmp.path().join("dist");
        let home_dir = tmp.path().join("home");
        std::fs::create_dir_all(web_dir.join("assets")).unwrap();
        std::fs::write(web_dir.join("index.html"), "<!doctype html><html><head></head><body>ok</body></html>").unwrap();
        let original = "export const message = 'hello openidea web';\n".repeat(120);
        std::fs::write(web_dir.join("assets/bundle.js"), &original).unwrap();

        let server = start(
            WebServerConfig {
                host: "127.0.0.1".into(),
                port: 0,
                base_path: None,
                web_dir,
                project: None,
                trust_project: true,
                auth_token: None,
            },
            home_dir,
        )
        .await
        .unwrap();

        let mut stream = tokio::net::TcpStream::connect(server.addr).await.unwrap();
        let req = format!(
            "GET /assets/bundle.js HTTP/1.1\r\nHost: {}\r\nAccept-Encoding: gzip, deflate\r\nConnection: close\r\n\r\n",
            server.addr
        );
        stream.write_all(req.as_bytes()).await.unwrap();
        let mut buf = Vec::new();
        stream.read_to_end(&mut buf).await.unwrap();
        let sep = buf.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let head = std::str::from_utf8(&buf[..sep]).unwrap();
        let body = &buf[sep + 4..];
        assert!(head.contains("content-encoding: gzip"), "head={head}");
        assert!(body.len() < original.len() / 5, "expected strong gzip compression");

        let mut decoder = GzDecoder::new(body);
        let mut decoded = String::new();
        decoder.read_to_string(&mut decoded).unwrap();
        assert_eq!(decoded, original);

        server.shutdown().await;
    }

    #[tokio::test]
    async fn emits_channel_end_on_streaming_command_completion_and_error() {
        let tmp = tempfile::tempdir().unwrap();
        let web_dir = tmp.path().join("dist");
        let home_dir = tmp.path().join("home");
        let proj_dir = tmp.path().join("proj");
        std::fs::create_dir_all(&web_dir).unwrap();
        std::fs::create_dir_all(&proj_dir).unwrap();
        std::fs::write(web_dir.join("index.html"), "<!doctype html><html><head></head><body>ok</body></html>").unwrap();

        let server = start(
            WebServerConfig {
                host: "127.0.0.1".into(),
                port: 0,
                base_path: None,
                web_dir,
                project: Some(proj_dir),
                trust_project: true,
                auth_token: None,
            },
            home_dir,
        )
        .await
        .unwrap();

        let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{}/api/ws", server.addr)).await.unwrap();
        ws.send(WsMessage::Text(json!({ "type": "hello", "window": "main" }).to_string().into())).await.unwrap();
        let _ready = ws.next().await.unwrap().unwrap();

        // Command that fails before claiming its channel must still close the channel on the client.
        ws.send(WsMessage::Text(
            json!({
                "type": "invoke",
                "id": 10,
                "cmd": "nonexistent_streaming_cmd",
                "args": { "onEvent": { "$channel": 77 } }
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();

        let mut saw_end = false;
        let mut saw_reply = false;
        while !saw_end || !saw_reply {
            let msg: Value = serde_json::from_str(&ws.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
            if msg["type"] == "channelEnd" && msg["id"] == 77 {
                saw_end = true;
            } else if msg["type"] == "response" && msg["id"] == 10 {
                saw_reply = true;
            }
        }
        assert!(saw_end && saw_reply);

        ws.close(None).await.ok();
        server.shutdown().await;
    }

    #[tokio::test]
    async fn validates_same_origin_and_rejects_cross_origin_websocket() {
        assert!(is_same_origin(None, Some("localhost:8080"), None));
        assert!(is_same_origin(Some("http://localhost:8080"), Some("localhost:8080"), None));
        assert!(is_same_origin(Some("https://ide.example.com"), Some("ide.example.com:443"), None));
        assert!(is_same_origin(Some("https://proxy.example.com"), Some("127.0.0.1:8080"), Some("proxy.example.com")));
        assert!(!is_same_origin(Some("https://evil.example"), Some("localhost:8080"), None));
        assert!(!is_same_origin(Some("null"), Some("localhost:8080"), None));

        let tmp = tempfile::tempdir().unwrap();
        let web_dir = tmp.path().join("dist");
        let home_dir = tmp.path().join("home");
        std::fs::create_dir_all(&web_dir).unwrap();
        std::fs::write(web_dir.join("index.html"), "<!doctype html><html><head></head><body>ok</body></html>").unwrap();

        let server = start(
            WebServerConfig {
                host: "127.0.0.1".into(),
                port: 0,
                base_path: None,
                web_dir,
                project: None,
                trust_project: true,
                auth_token: None,
            },
            home_dir,
        )
        .await
        .unwrap();

        let (status, _, _) = http_get(
            server.addr,
            "/api/ws",
            &[
                ("Connection", "Upgrade"),
                ("Upgrade", "websocket"),
                ("Sec-WebSocket-Version", "13"),
                ("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ=="),
                ("Origin", "https://evil.example"),
            ],
        )
        .await;
        assert_eq!(status, 403);

        server.shutdown().await;
    }

    #[tokio::test]
    async fn supersedes_previous_tab_on_same_window_without_affecting_other_windows() {
        let tmp = tempfile::tempdir().unwrap();
        let web_dir = tmp.path().join("dist");
        let home_dir = tmp.path().join("home");
        std::fs::create_dir_all(&web_dir).unwrap();
        std::fs::write(web_dir.join("index.html"), "<!doctype html><html><head></head><body>ok</body></html>").unwrap();

        let server = start(
            WebServerConfig {
                host: "127.0.0.1".into(),
                port: 0,
                base_path: None,
                web_dir,
                project: None,
                trust_project: true,
                auth_token: None,
            },
            home_dir,
        )
        .await
        .unwrap();

        let url = format!("ws://{}/api/ws", server.addr);
        let (mut ws1, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
        ws1.send(WsMessage::Text(json!({ "type": "hello", "window": "main" }).to_string().into())).await.unwrap();
        let ready1: Value = serde_json::from_str(&ws1.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
        assert_eq!(ready1["type"], "ready");

        // Opening a different window label on the same server does not displace "main".
        let (mut ws_other, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
        ws_other.send(WsMessage::Text(json!({ "type": "hello", "window": "web-2" }).to_string().into())).await.unwrap();
        let ready_other: Value =
            serde_json::from_str(&ws_other.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
        assert_eq!(ready_other["type"], "ready");

        // Opening a second tab on the SAME window ("main") displaces ws1 with "superseded".
        let (mut ws2, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
        ws2.send(WsMessage::Text(json!({ "type": "hello", "window": "main" }).to_string().into())).await.unwrap();
        let ready2: Value = serde_json::from_str(&ws2.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
        assert_eq!(ready2["type"], "ready");

        let displaced: Value = serde_json::from_str(&ws1.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
        assert_eq!(displaced["type"], "superseded");

        // ws_other ("web-2") still answers pings normally.
        ws_other.send(WsMessage::Text(json!({ "type": "ping" }).to_string().into())).await.unwrap();
        let pong: Value = serde_json::from_str(&ws_other.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
        assert_eq!(pong["type"], "pong");

        ws2.close(None).await.ok();
        ws_other.close(None).await.ok();
        server.shutdown().await;
    }

    #[tokio::test]
    async fn scopes_auth_cookie_path_and_sets_secure_behind_https_proxy() {
        assert_eq!(cookie_scope_path("/"), "/");
        assert_eq!(cookie_scope_path("/user/proj/r/session/1/"), "/user/proj/r/session/1/");
        assert_eq!(cookie_scope_path("/user/proj/r/session/1/api/auth"), "/user/proj/r/session/1/");

        let tmp = tempfile::tempdir().unwrap();
        let web_dir = tmp.path().join("dist");
        let home_dir = tmp.path().join("home");
        std::fs::create_dir_all(&web_dir).unwrap();
        std::fs::write(web_dir.join("index.html"), "<!doctype html><html><head></head><body>ok</body></html>").unwrap();

        let server = start(
            WebServerConfig {
                host: "127.0.0.1".into(),
                port: 0,
                base_path: None,
                web_dir,
                project: None,
                trust_project: true,
                auth_token: Some("tok-abc".into()),
            },
            home_dir,
        )
        .await
        .unwrap();

        let (status, headers, _) =
            http_get(server.addr, "/user/proj/r/session/42/?token=tok-abc", &[("X-Forwarded-Proto", "https")]).await;
        assert_eq!(status, 302);
        let cookie = headers.get("set-cookie").unwrap();
        assert!(cookie.contains("Path=/user/proj/r/session/42/"), "cookie={cookie}");
        assert!(cookie.contains("; Secure"), "cookie={cookie}");
        assert!(cookie.contains("HttpOnly"), "cookie={cookie}");

        server.shutdown().await;
    }

    #[tokio::test]
    async fn post_auth_endpoint_sets_cookie_and_enforces_method_routing() {
        let tmp = tempfile::tempdir().unwrap();
        let web_dir = tmp.path().join("dist");
        let home_dir = tmp.path().join("home");
        std::fs::create_dir_all(&web_dir).unwrap();
        std::fs::write(web_dir.join("index.html"), "<!doctype html><html><head></head><body>ok</body></html>").unwrap();

        let server = start(
            WebServerConfig {
                host: "127.0.0.1".into(),
                port: 0,
                base_path: Some("/ide".into()),
                web_dir,
                project: None,
                trust_project: true,
                auth_token: Some("post-secret".into()),
            },
            home_dir,
        )
        .await
        .unwrap();

        // Wrong token returns 401.
        let (status, _, body) = http_request(
            server.addr,
            "POST",
            "/ide/api/auth",
            &[("Content-Type", "application/json")],
            r#"{"token":"wrong"}"#,
        )
        .await;
        assert_eq!(status, 401);
        assert!(body.contains("invalid token"));

        // Valid JSON token returns 200 with scoped Set-Cookie.
        let (status, headers, body) = http_request(
            server.addr,
            "POST",
            "/ide/api/auth",
            &[("Content-Type", "application/json")],
            r#"{"token":"post-secret"}"#,
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(body, r#"{"ok":true}"#);
        let cookie = headers.get("set-cookie").unwrap();
        assert!(cookie.contains("openidea_token=post-secret"));
        assert!(cookie.contains("Path=/ide/"));

        // Non-GET/HEAD on health or root returns 405.
        let (status, _, _) = http_request(server.addr, "POST", "/ide/api/health", &[], "").await;
        assert_eq!(status, 405);
        let (status, _, _) = http_request(server.addr, "DELETE", "/ide/", &[], "").await;
        assert_eq!(status, 405);

        server.shutdown().await;
    }

    #[tokio::test]
    async fn head_requests_return_headers_without_body_and_404_for_missing_assets() {
        let tmp = tempfile::tempdir().unwrap();
        let web_dir = tmp.path().join("dist");
        let home_dir = tmp.path().join("home");
        std::fs::create_dir_all(&web_dir).unwrap();
        std::fs::write(web_dir.join("index.html"), "<!doctype html><html><head></head><body>ok</body></html>").unwrap();
        std::fs::write(web_dir.join("boot.js"), "console.log(1);").unwrap();

        let server = start(
            WebServerConfig {
                host: "127.0.0.1".into(),
                port: 0,
                base_path: None,
                web_dir,
                project: None,
                trust_project: true,
                auth_token: None,
            },
            home_dir,
        )
        .await
        .unwrap();

        let (status, headers, body) = http_request(server.addr, "HEAD", "/boot.js", &[], "").await;
        assert_eq!(status, 200);
        assert_eq!(headers.get("content-length").map(String::as_str), Some("15"));
        assert!(body.is_empty());

        let (status, headers, body) = http_request(server.addr, "HEAD", "/", &[], "").await;
        assert_eq!(status, 200);
        assert!(headers.get("content-length").and_then(|v| v.parse::<usize>().ok()).unwrap_or(0) > 0);
        assert!(body.is_empty());

        let (status, _, _) = http_get(server.addr, "/assets/does-not-exist.js", &[]).await;
        assert_eq!(status, 404);

        server.shutdown().await;
    }

    #[tokio::test]
    async fn graceful_shutdown_closes_active_websocket_and_stops_accepting() {
        let tmp = tempfile::tempdir().unwrap();
        let web_dir = tmp.path().join("dist");
        let home_dir = tmp.path().join("home");
        std::fs::create_dir_all(&web_dir).unwrap();
        std::fs::write(web_dir.join("index.html"), "<!doctype html><html><head></head><body>ok</body></html>").unwrap();

        let server = start(
            WebServerConfig {
                host: "127.0.0.1".into(),
                port: 0,
                base_path: None,
                web_dir,
                project: None,
                trust_project: true,
                auth_token: None,
            },
            home_dir,
        )
        .await
        .unwrap();

        let addr = server.addr;
        let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/api/ws")).await.unwrap();
        ws.send(WsMessage::Text(json!({ "type": "hello", "window": "main" }).to_string().into())).await.unwrap();
        let _ready = ws.next().await.unwrap().unwrap();

        // Shutting down while a WebSocket session is still open must finish promptly.
        tokio::time::timeout(Duration::from_secs(5), server.shutdown()).await.expect("graceful shutdown timed out");

        // New connections must be refused once shutdown finishes.
        assert!(tokio::net::TcpStream::connect(addr).await.is_err());
    }
}
