//! Cancellable, non-interactive Search Everywhere `#[command]` entry point.

pub use ide_host_plugins::search::{MAX_RESULTS, PluginSearchItem, PluginSearchPage, PluginSearchTarget};

use super::PluginHost;
use ide_command::command;
use ide_core::{IdeError, IdeResult, RequestId};
use ide_host_plugins::ide_plugin::Invocation;
use std::sync::Arc;
use std::time::Duration;

/// One page of `plugin_id`'s results for its search `category`. Cancellable with
/// `cancel_request(request)`.
#[allow(clippy::too_many_arguments)]
#[command(trust = trusted)]
pub async fn plugin_search(
    host: &crate::Host,
    plugins: &Arc<PluginHost>,
    window: &str,
    plugin_id: String,
    category: String,
    query: String,
    limit: u32,
    request: RequestId,
) -> IdeResult<PluginSearchPage> {
    if query.len() > 1024 || !(1..=MAX_RESULTS).contains(&limit) {
        return Err(IdeError::invalid("search query exceeds 1024 bytes or limit is outside 1–200"));
    }
    let root = host.project(window).ok().map(|p| p.root.clone());
    let invocation = Invocation { workspace_root: root, client: Some(window.to_owned()), ..Default::default() };
    let cancel = host.begin_project_request(window, request);
    let worker_cancel = cancel.clone();
    let plugins = plugins.clone();
    // Startup and file reads can outlive a provider call. The request still returns
    // promptly; the worker checks this token before doing or publishing more work.
    let result = tokio::select! {
        _ = cancel.cancelled() => Err(IdeError::cancelled()),
        result = tokio::time::timeout(Duration::from_secs(2), host.blocking(move || {
            plugins.search_category(&plugin_id, &category, query, limit, invocation, &worker_cancel)
        })) => match result {
            Ok(result) => result,
            Err(_) => Err(IdeError::new(ide_core::error::ErrorKind::TimedOut, "plugin search timed out")),
        },
    };
    cancel.cancel();
    host.end_request(request);
    result
}

ide_command::domain!(plugins_search: plugin_search);
