//! The team's project configuration (plans/4.md §2): what used to be committed as
//! `.thoughtworks/*.toml` (the project settings layer, shared run configurations, project data
//! sources) exported to `.thoughtworks/project.export.json`, which can be committed, and
//! imported from it. Nothing secret goes in: passwords stay in the credential store, a password
//! written in a data source URL is left out, and plugin-owned sources stay with their plugin.
//! Sensitive settings and run env/header values are exported as `<secret>` placeholders.
//! Imports reject those placeholders before changing any project configuration; replace
//! them with the receiving machine's credentials before applying the bundle.
//!
//! The hash of the file last exported or imported here is kept per project, so opening a
//! project only offers an import when a teammate changed the file.

use crate::Host;
use ide_core::settings::Settings;
use ide_core::{IdeError, IdeResult, project_dir};
use ide_db::DataSource;
use ide_workspace::settings::SettingsScope;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use std::path::{Path, PathBuf};

pub const FILE: &str = "project.export.json";
const FORMAT: &str = "thoughtworks-project";
const VERSION: u32 = 1;
/// `app_state` namespace of the last exported / imported hash, by project key.
const STATE: &str = "project-export";

#[derive(Serialize, Deserialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Bundle {
    format: String,
    version: u32,
    /// The project settings layer (only values that differ from the defaults).
    #[serde(default)]
    settings: serde_json::Map<String, Json>,
    /// The shared run configurations document (`configurations`, `templates`).
    #[serde(default)]
    run: serde_json::Map<String, Json>,
    #[serde(default)]
    data_sources: Vec<DataSource>,
}

/// What opening a project found: a configuration file changed since this machine last
/// exported or imported it.
#[derive(Serialize, specta::Type, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProjectExportStatus {
    pub path: PathBuf,
    /// The file differs from what was last exported or imported here.
    pub changed: bool,
}

pub fn path(root: &Path) -> PathBuf {
    project_dir::path(root, FILE)
}

fn state(host: &Host) -> ide_store::kv::KvRepo {
    ide_store::kv::KvRepo::new(ide_store::app_store(&host.config_dir))
}

fn hash(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

fn remember(host: &Host, root: &Path, bytes: &[u8]) -> IdeResult<()> {
    let key = ide_store::project_key(root);
    Ok(state(host).put(STATE, &key, Some(&Json::String(hash(bytes))))?)
}

/// Whether the project has a configuration file, and if it changed since it was last
/// exported or imported on this machine.
pub fn status(host: &Host, window: &str) -> IdeResult<Option<ProjectExportStatus>> {
    let project = host.project(window)?;
    let file = path(&project.root);
    let bytes = match std::fs::read(&file) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let known = state(host).get(STATE, &ide_store::project_key(&project.root))?;
    let changed = known.as_ref().and_then(Json::as_str) != Some(hash(&bytes).as_str());
    Ok(Some(ProjectExportStatus { path: file, changed }))
}

/// Project Settings › Export Project Configuration: writes `.thoughtworks/project.export.json`.
pub fn export(host: &Host, window: &str) -> IdeResult<PathBuf> {
    let project = host.project(window)?;
    if project.light {
        return Err(IdeError::invalid("no project is open"));
    }
    let root = &project.root;
    let settings = match project.settings.layer_tree(SettingsScope::Project) {
        Some(Json::Object(map)) => map,
        _ => Default::default(),
    };
    let run = match ide_run::shared_configs_doc(root)? {
        Some(Json::Object(map)) => map,
        _ => Default::default(),
    };
    let data_sources =
        ide_db::source::load(root)?.into_iter().filter(|s| s.plugin_owner.is_none()).map(shareable).collect();
    let bundle = Bundle { format: FORMAT.into(), version: VERSION, settings, run, data_sources };
    let mut document = serde_json::to_value(&bundle).map_err(|e| IdeError::internal(e.to_string()))?;
    ide_ssh::secrets::SecretReferences::redact_json(&mut document);
    let mut bytes = serde_json::to_vec_pretty(&document).map_err(|e| IdeError::internal(e.to_string()))?;
    bytes.push(b'\n');
    let file = path(root);
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    ide_vfs::write_atomic(&file, &bytes)?;
    remember(host, root, &bytes)?;
    Ok(file)
}

/// A data source as shared: without the password a URL may carry.
fn shareable(mut source: DataSource) -> DataSource {
    if source.url_password().is_some() {
        source.url = without_url_password(&source.url);
    }
    source
}

/// `scheme://user:secret@host` → `scheme://user@host`.
fn without_url_password(url: &str) -> String {
    let Some(scheme_end) = url.find("://").map(|i| i + 3) else { return url.to_owned() };
    let rest = &url[scheme_end..];
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let Some(at) = rest[..authority_end].rfind('@') else { return url.to_owned() };
    let user = rest[..at].split(':').next().unwrap_or_default();
    format!("{}{user}@{}", &url[..scheme_end], &rest[at + 1..])
}

/// Import Team Configuration: replaces the project settings layer, the shared run
/// configurations and the project's data sources (plugin-owned ones kept) with the file's.
/// Returns the new effective settings.
pub async fn import(host: &Host, window: &str) -> IdeResult<Settings> {
    let project = host.project(window)?;
    project.require_trust()?;
    let root = project.root.clone();
    let bytes = std::fs::read(path(&root))?;
    let mut document: Json =
        serde_json::from_slice(&bytes).map_err(|_| IdeError::invalid("not a ThoughtWorks project configuration"))?;
    ide_ssh::secrets::SecretReferences::reject_placeholders(&mut document)?;
    let bundle: Bundle =
        serde_json::from_value(document).map_err(|_| IdeError::invalid("not a ThoughtWorks project configuration"))?;
    if bundle.format != FORMAT || bundle.version > VERSION {
        return Err(IdeError::invalid("not a ThoughtWorks project configuration, or one from a newer version"));
    }
    if bundle.data_sources.iter().any(|s| s.global || s.plugin_owner.is_some()) {
        return Err(IdeError::invalid("a project configuration holds project data sources only"));
    }
    // Validate everything before changing anything.
    ide_run::check_shared_configs_doc(&Json::Object(bundle.run.clone()))?;
    let mut sources = bundle.data_sources;
    sources.extend(project.db.sources()?.into_iter().filter(|s| s.global || s.plugin_owner.is_some()));
    let settings = project.settings.replace_layer(SettingsScope::Project, Json::Object(bundle.settings), "import")?;
    ide_run::put_shared_configs_doc(&root, &Json::Object(bundle.run))?;
    project.db.save_sources(sources).await?;
    remember(host, &root, &bytes)?;
    Ok(settings)
}

/// Not importing: the file's current content is not offered again.
pub fn dismiss(host: &Host, window: &str) -> IdeResult<()> {
    let project = host.project(window)?;
    let bytes = std::fs::read(path(&project.root))?;
    remember(host, &project.root, &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_passwords_are_left_out() {
        assert_eq!(without_url_password("postgres://me:hunter2@db:5432/app?x=1"), "postgres://me@db:5432/app?x=1");
        assert_eq!(without_url_password("jdbc:mysql://me:p@ss@db/app"), "jdbc:mysql://me@db/app");
        assert_eq!(without_url_password("postgres://db/app"), "postgres://db/app");
    }
}
