//! Project-owned run-target `#[command]` entry points (core registration state lives in `ide-host-plugins`).

pub use ide_host_plugins::run_targets::RegisteredRunTarget;

use super::PluginHost;
use crate::Host;
use ide_command::command;
use ide_core::IdeResult;
use std::sync::Arc;

#[command(trust = trusted)]
pub async fn plugin_run_targets(
    host: &Host,
    plugins: &Arc<PluginHost>,
    window: &str,
) -> IdeResult<Vec<RegisteredRunTarget>> {
    list(host, plugins, window)
}

#[command(trust = trusted)]
pub async fn plugin_answer_run_target(
    host: &Arc<Host>,
    plugins: &Arc<PluginHost>,
    window: &str,
    id: String,
    use_target: bool,
) -> IdeResult<ide_core::settings::Settings> {
    let (shared, plugins, window) = (host.clone(), plugins.clone(), window.to_owned());
    host.blocking(move || answer(&shared, &plugins, &window, &id, use_target)).await
}

pub fn list(host: &crate::Host, plugins: &PluginHost, window: &str) -> IdeResult<Vec<RegisteredRunTarget>> {
    Ok(plugins.run_targets(&host.project(window)?.root))
}

/// The first answer wins across the project's windows. Only Use changes settings.
pub fn answer(
    host: &crate::Host,
    plugins: &PluginHost,
    window: &str,
    id: &str,
    use_target: bool,
) -> IdeResult<ide_core::settings::Settings> {
    host.require_trust(window)?;
    let project = host.project(window)?;
    plugins.answer_run_target(&project.root, id, use_target, || {
        let scope = ide_workspace::SettingsScope::Project;
        for key in ["run.defaultTarget", "languages.php.runTarget", "languages.node.runTarget"] {
            project.settings.set(scope, key, serde_json::json!(id))?;
            for window in host.windows_for_root(&project.root) {
                if let Ok(open) = host.project(&window) {
                    open.settings.reload();
                    open.sink.emit(ide_core::IdeEvent::SettingsChanged { key: key.into() });
                }
            }
        }
        Ok(())
    })?;
    Ok(project.settings.effective())
}

ide_command::domain!(plugins_run_targets: plugin_answer_run_target, plugin_run_targets);
