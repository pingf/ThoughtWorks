//! Browser adapters for plugin panels and their binary frame stream.
use super::{ServerState, WebEventHub, text_response};
use crate::catalogue::TrustClass;
use crate::plugins::{HostWorkspace, PluginHost, sidecar};
use crate::rpc::Dispatcher;
use bytes::Bytes;
use futures::{SinkExt, StreamExt};
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::{Method, Request, Response, StatusCode, header};
use ide_core::{IdeError, IdeResult};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio_tungstenite::{WebSocketStream, tungstenite::Message};

pub(super) async fn start_plugins(
    host: &Arc<crate::Host>,
    hub: Arc<WebEventHub>,
) -> IdeResult<Option<Arc<PluginHost>>> {
    let dir = host.data_dir.join("plugins");
    let host = host.clone();
    tokio::task::spawn_blocking(move || {
        if !sidecar::has_packages(&dir) {
            return Ok(None);
        }
        let sink = move |window: Option<&str>, event| hub.emit_plugin(window, event);
        let plugins = Arc::new(PluginHost::new(dir, Arc::new(sink), ide_plugin::Limits::default())?);
        plugins.set_workspace(Some(Arc::new(HostWorkspace(Arc::downgrade(&host)))));
        host.set_plugin_host(&plugins);
        plugins.load_all();
        plugins.startup_finished();
        Ok(Some(plugins))
    })
    .await
    .map_err(|e| IdeError::internal(e.to_string()))?
}

#[derive(Default)]
pub(super) struct AssetKeys(Mutex<HashMap<String, String>>);

impl AssetKeys {
    fn issue(&self, plugin: String) -> String {
        self.0.lock().entry(plugin).or_insert_with(super::generate_token).clone()
    }

    fn allows(&self, plugin: &str, key: &str) -> bool {
        self.0.lock().get(plugin).is_some_and(|expected| expected == key)
    }
}

pub(super) fn register(dispatcher: &mut Dispatcher, keys: Option<Arc<AssetKeys>>) {
    dispatcher.add("plugin_browser_list", TrustClass::Always, |call| async move {
        let project = call.host.project(&call.window).ok();
        Ok(call.host.plugin_host().map(|plugins| plugins.list(project.as_ref().map(|p| p.root.as_path()))))
    });
    dispatcher.add("plugin_browser_page", TrustClass::OutsideRestricted, move |call| {
        let keys = keys.clone();
        async move {
            let keys = keys.ok_or_else(|| IdeError::not_found("no web plugins installed"))?;
            let plugins = call.host.plugin_host().ok_or_else(|| IdeError::not_found("no web plugins installed"))?;
            let id: String = call.arg("pluginId")?;
            let page = plugins.web_page(&id, &call.arg::<String>("view")?)?;
            Ok(format!("{}/{}", keys.issue(id), page.path))
        }
    });
    dispatcher.add("plugin_set_enabled", TrustClass::OutsideRestricted, |call| async move {
        let plugins = call.host.plugin_host().ok_or_else(|| IdeError::not_found("no web plugins installed"))?;
        let id: String = call.arg("id")?;
        let enabled = call.arg("enabled")?;
        call.host.blocking(move || plugins.set_enabled(&id, enabled)).await
    });
    dispatcher.add("plugin_uninstall", TrustClass::OutsideRestricted, |call| async move {
        let plugins = call.host.plugin_host().ok_or_else(|| IdeError::not_found("no web plugins installed"))?;
        let id: String = call.arg("id")?;
        call.host.blocking(move || plugins.uninstall(&id)).await
    });
    dispatcher.add("plugin_grant", TrustClass::OutsideRestricted, |call| async move {
        let plugins = call.host.plugin_host().ok_or_else(|| IdeError::not_found("no web plugins installed"))?;
        let id: String = call.arg("id")?;
        let consent = call.arg("consent")?;
        call.host.blocking(move || plugins.grant(&id, &consent)).await
    });
    dispatcher.add("plugin_reload", TrustClass::OutsideRestricted, |call| async move {
        let plugins = call.host.plugin_host().ok_or_else(|| IdeError::not_found("no web plugins installed"))?;
        let id: String = call.arg("id")?;
        call.host.blocking(move || plugins.reload(&id)).await
    });
}

pub(super) fn asset_path(path: &str) -> Option<&str> {
    path.split_once("/api/plugin-assets/").map(|(_, rest)| rest)
}

pub(super) async fn serve_asset(state: &ServerState, req: &Request<Incoming>, path: &str) -> Response<Full<Bytes>> {
    let not_found = || text_response(StatusCode::NOT_FOUND, "text/plain", "Plugin page not found");
    if req.method() != Method::GET && req.method() != Method::HEAD {
        return text_response(StatusCode::METHOD_NOT_ALLOWED, "text/plain", "Method Not Allowed");
    }
    // A scoped URL lets an opaque-origin frame fetch its own module scripts without cookies.
    let Some((key, path)) = path.split_once('/') else { return not_found() };
    let Some(plugins) = state.plugins.clone() else { return not_found() };
    // encodeURIComponent escapes form delimiters. Use the URL crate's decoder on that single field.
    if path.contains(['+', '&', '=']) {
        return not_found();
    }
    let Some((path, _)) = url::form_urlencoded::parse(path.as_bytes()).next() else { return not_found() };
    let Some((plugin, asset)) = path.split_once('/') else { return not_found() };
    if !state.plugin_asset_keys.as_ref().is_some_and(|keys| keys.allows(plugin, key)) {
        return not_found();
    }
    let (plugin, asset) = (plugin.to_owned(), asset.to_owned());
    let Ok(Ok(file)) = tokio::task::spawn_blocking(move || plugins.web_file(&plugin, &asset)).await else {
        return not_found();
    };
    let mut response = Response::builder()
        .header(header::CONTENT_TYPE, file.mime)
        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::REFERRER_POLICY, "no-referrer")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff");
    let body = if file.mime.starts_with("text/html") {
        let frames = file.frames.filter(|frames| !frames.is_empty()).map_or_else(|| "'none'".into(), |f| f.join(" "));
        response = response.header(
            header::CONTENT_SECURITY_POLICY,
            format!(
                "sandbox allow-scripts; default-src 'none'; script-src 'self' 'unsafe-inline' 'wasm-unsafe-eval'; \
             style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self' data:; \
             media-src 'self' data: blob:; frame-src {frames}; base-uri 'none'; form-action 'none'"
            ),
        );
        bridge_page(&file.bytes).into()
    } else {
        file.bytes.into()
    };
    response
        .body(Full::new(if req.method() == Method::HEAD { Bytes::new() } else { body }))
        .unwrap_or_else(|_| not_found())
}

fn bridge_page(html: &[u8]) -> String {
    const BRIDGE: &str = include_str!("../../../../src/features/plugins/views/frame-bridge.js");
    let html = String::from_utf8_lossy(html);
    let lower = html.to_ascii_lowercase();
    let insertion = ["<head", "<html"]
        .into_iter()
        .find_map(|tag| {
            let at = lower.find(tag)?;
            Some(at + lower[at..].find('>')? + 1)
        })
        .unwrap_or(0);
    format!(
        "{}<script>({})(null);</script>{}",
        &html[..insertion],
        BRIDGE.trim().trim_end_matches(';'),
        &html[insertion..],
    )
}

pub(super) struct Socket {
    pub ticket: String,
    pub window: String,
    pub receiver: Arc<sidecar::MediaReceiver>,
}

pub(super) async fn serve_socket<S>(mut ws: WebSocketStream<S>, media: &Socket)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let mut pull = false;
    let mut keepalive =
        tokio::time::interval_at(tokio::time::Instant::now() + super::WS_PING_INTERVAL, super::WS_PING_INTERVAL);
    loop {
        let packet = tokio::select! {
            _ = media.receiver.cancellation().cancelled() => break,
            next = ws.next() => match next {
                Some(Ok(Message::Text(text))) if text == "next" && !pull => {
                    pull = true;
                    continue;
                }
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                _ => break,
            },
            frame = media.receiver.next(), if pull => {
                let Ok(frame) = frame else { break };
                pull = false;
                Message::Binary(frame)
            }
            _ = keepalive.tick() => Message::Ping(Bytes::new()),
        };
        tokio::select! {
            _ = media.receiver.cancellation().cancelled() => break,
            result = tokio::time::timeout(Duration::from_secs(5), ws.send(packet)) => {
                if !result.is_ok_and(|r| r.is_ok()) { break; }
            }
        }
    }
}
