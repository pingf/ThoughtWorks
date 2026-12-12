use ide_core::settings::Settings;
use ide_core::{IdeError, IdeResult, project_dir};
use ide_store::settings::{ConfigRepo, Layer};
use ide_store::{app_store, project_key};
use parking_lot::RwLock;
use serde::Deserialize;
use serde_json::Value as Json;
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use toml_edit::{DocumentMut, Item, Table};

/// The UI languages the frontend ships (`LOCALES` in `src/platform/i18n.ts`).
pub const UI_LOCALES: &[&str] = &["en", "zh", "zh-TW", "ko", "fr", "pl", "pt", "es", "tr"];

/// Maps an OS language tag (`tr-TR`, `fr_CA.UTF-8`, `zh-Hant-HK`) to one of [`UI_LOCALES`], English otherwise.
pub fn ui_locale_for(language: &str) -> &'static str {
    let normalized = language.trim().to_ascii_lowercase();
    let mut parts = normalized.split(['-', '_', '.', '@']);
    let base = parts.next().unwrap_or_default();
    if base == "zh" {
        return if matches!(parts.next(), Some("tw" | "hk" | "mo" | "hant")) { "zh-TW" } else { "zh" };
    }
    UI_LOCALES.iter().copied().find(|locale| *locale == base).unwrap_or("en")
}

/// Seeds `appearance.locale` from the OS language when the profile has no global settings yet.
pub fn initialize_global_locale(config_dir: &Path, system_language: impl FnOnce() -> Option<String>) -> io::Result<()> {
    let file = config_dir.join(PROJECT_FILE);
    match std::fs::symlink_metadata(&file) {
        Ok(_) => return Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    if ConfigRepo::new(app_store(config_dir)).layer(Layer::Global).ok().flatten().is_some() {
        return Ok(());
    }
    let mut settings = tempfile::NamedTempFile::new_in(config_dir)?;
    let mut appearance = Table::new();
    appearance["locale"] = toml_edit::value(ui_locale_for(&system_language().unwrap_or_default()));
    let mut document = DocumentMut::new();
    document["appearance"] = Item::Table(appearance);
    settings.write_all(document.to_string().as_bytes())?;
    match settings.persist_noclobber(file) {
        Ok(_) => Ok(()),
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error.error),
    }
}

/// Layered settings: defaults → the global layer → the project layer, stored in DuckDB
/// (plans/4.md §3.2): the global layer in the application's data directory, a project's in
/// `<project>/.thoughtworks/project.duckdb`. A `settings.toml` found where the layer used to
/// live is imported once and moved to `legacy/`.
/// Sensitive MCP env/header values and revision values contain immutable keychain
/// references. Legacy TOML is sanitized only after the database commit; a failed
/// archive keeps its receipt and source for a safe retry. Exported credentials,
/// including the proxy password, become placeholders that imports reject.
///
/// Keys use the camelCase names of the serde [`Settings`] struct, e.g. `editor.fontSize`.
/// A layer whose values have the wrong type is logged and ignored as a whole.
const PROJECT_FILE: &str = "settings.toml";
const GLOBAL_FILE: &str = "settings.toml";
const SNAPSHOT_HEADER: &str = "# ThoughtWorks read-only compatibility snapshot; database is authoritative.\n";

pub struct SettingsStore {
    global: Source,
    project: Option<Source>,
    effective: RwLock<Settings>,
}

/// Where one layer is stored, and the TOML file it was imported from.
struct Source {
    repo: ConfigRepo,
    key: String,
    root: Option<String>,
    legacy_file: PathBuf,
    credentials_checked: AtomicBool,
    error: RwLock<Option<String>>,
}

impl Source {
    fn layer(&self) -> Layer<'_> {
        match &self.root {
            None => Layer::Global,
            Some(root) => Layer::Project { key: &self.key, root },
        }
    }

    fn read_result(&self) -> IdeResult<Option<Json>> {
        if let Some(mut layer) = self.repo.layer(self.layer())? {
            if !self.credentials_checked.load(Ordering::Acquire) && !self.repo.credentials_migrated(self.layer())? {
                let original = layer.clone();
                self.secrets().protect_json(&mut layer)?;
                let mut changes = Vec::new();
                for before in self.repo.revisions(self.layer(), i64::MAX as usize)? {
                    let mut after = before.clone();
                    after.old_value = self.protect_revision(&before.key, before.old_value.as_ref())?;
                    after.new_value = self.protect_revision(&before.key, before.new_value.as_ref())?;
                    if before != after {
                        changes.push((before, after));
                    }
                }
                self.repo.migrate_credentials(self.layer(), &original, &layer, &changes)?;
            }
            self.credentials_checked.store(true, Ordering::Release);
            *self.error.write() = None;
            let _ = self.repo.clear_migration_failure(&self.legacy_file);
            return Ok(Some(layer));
        }
        let text = match std::fs::read_to_string(&self.legacy_file) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                *self.error.write() = None;
                let _ = self.repo.clear_migration_failure(&self.legacy_file);
                return Ok(None);
            }
            Err(e) => return Err(e.into()),
        };
        if text.starts_with(SNAPSHOT_HEADER) {
            return Ok(None);
        }
        let mut layer = parse_layer(&text).map_err(IdeError::invalid)?;
        try_merge(&mut defaults_json(), layer.clone()).map_err(IdeError::invalid)?;
        let hash = blake3::hash(text.as_bytes()).to_hex().to_string();
        self.secrets().protect_json(&mut layer)?;
        self.repo.import_layer(self.layer(), &layer, &self.legacy_file, &hash)?;
        if let Err(error) = self.retry_retirement() {
            self.report_failure(&error);
        }
        self.repo.layer(self.layer()).map_err(IdeError::from)
    }

    fn retry_retirement(&self) -> IdeResult<()> {
        let Some(mut outcome) = self.repo.migration_record(&self.legacy_file)? else { return Ok(()) };
        if outcome.get("status").and_then(Json::as_str) != Some("imported") || !self.legacy_file.exists() {
            return Ok(());
        }
        let bytes = std::fs::read(&self.legacy_file)?;
        let hash = blake3::hash(&bytes).to_hex().to_string();
        if outcome.get("hash").and_then(Json::as_str) != Some(&hash) {
            return Err(IdeError::invalid(
                "Imported settings.toml changed before archival. Preserve your edits and resolve the migration report before retrying.",
            ));
        }
        let text = std::str::from_utf8(&bytes)
            .map_err(|_| IdeError::invalid("Legacy settings are not UTF-8; source retained"))?;
        let original = parse_layer(text)
            .map_err(|_| IdeError::invalid("Cannot sanitize legacy settings.toml; source retained"))?;
        let mut protected = original.clone();
        self.secrets().protect_json(&mut protected)?;
        if protected != original {
            let sanitized = serialize_layer(protected)
                .map_err(|_| IdeError::internal("Cannot serialize sanitized settings; source retained"))?;
            ide_vfs::write_atomic(&self.legacy_file, sanitized.as_bytes()).map_err(|_| IdeError::unavailable(
                "Settings are committed, but credentials could not be removed from settings.toml. Check file/folder permissions and reopen to retry; the original is retained."))?;
            outcome["hash"] = blake3::hash(sanitized.as_bytes()).to_hex().to_string().into();
            self.repo.record_migration(&self.legacy_file, &outcome)?;
        }
        ide_store::legacy::retire(&self.legacy_file);
        if self.legacy_file.exists() {
            let reason = "Settings are committed and sanitized, but settings.toml could not be moved to legacy/. Check folder permissions and reopen to retry.";
            outcome["reason"] = reason.into();
            self.repo.record_migration(&self.legacy_file, &outcome)?;
            return Err(IdeError::unavailable(reason));
        }
        if let Some(outcome) = outcome.as_object_mut() {
            outcome.remove("reason");
        }
        self.repo.record_migration(&self.legacy_file, &outcome)?;
        Ok(())
    }

    fn read(&self) -> Option<Json> {
        match self.read_result() {
            Ok(layer) => layer,
            Err(error) => {
                self.report_failure(&error);
                None
            }
        }
    }

    fn report_failure(&self, error: &IdeError) {
        tracing::warn!(path = %self.legacy_file.display(), %error, "settings migration/read failed; source retained");
        *self.error.write() = Some(error.to_string());
        // Preserve the imported receipt and its exact source hash for retry.
        let mut outcome = self
            .repo
            .migration_record(&self.legacy_file)
            .ok()
            .flatten()
            .filter(|value| value.get("status").and_then(Json::as_str) == Some("imported"))
            .unwrap_or_else(|| {
                serde_json::json!({"status": "failed", "hash":
                std::fs::read(&self.legacy_file).ok().map(|bytes| blake3::hash(&bytes).to_hex().to_string())})
            });
        outcome["reason"] = error.to_string().into();
        if let Err(report_error) = self.repo.record_migration(&self.legacy_file, &outcome) {
            tracing::warn!(%report_error, "cannot persist settings migration failure report");
        }
    }

    fn secrets(&self) -> ide_ssh::secrets::SecretReferences {
        let scope = if self.root.is_some() { "project" } else { "global" };
        ide_ssh::secrets::SecretReferences::new(format!("settings/{scope}/{}/{}", self.key, self.legacy_file.display()))
    }

    fn protect_revision(&self, key: &str, value: Option<&Json>) -> IdeResult<Option<Json>> {
        let Some(value) = value else { return Ok(None) };
        let mut tree = if key == "*" { value.clone() } else { serde_json::json!({}) };
        let segments: Vec<&str> = key.split('.').collect();
        if key != "*" {
            set_in_tree(&mut tree, &segments, Some(value.clone()));
        }
        self.secrets().protect_json(&mut tree)?;
        Ok(if key == "*" { Some(tree) } else { get_in_tree(&tree, &segments).cloned() })
    }

    fn write(
        &self,
        layer: &Json,
        key: &str,
        old: Option<&Json>,
        new: Option<&Json>,
        by: &str,
        expected: Option<&Json>,
    ) -> IdeResult<()> {
        let mut protected = layer.clone();
        self.secrets().protect_json(&mut protected)?;
        let old = self.protect_revision(key, old)?;
        let new = if new.is_none() {
            None
        } else if key == "*" {
            Some(protected.clone())
        } else {
            get_in_tree(&protected, &key.split('.').collect::<Vec<_>>()).cloned()
        };
        self.repo.put_layer_checked(self.layer(), &protected, Some((key, old.as_ref(), new.as_ref())), by, expected)?;
        self.refresh_snapshot();
        Ok(())
    }

    fn snapshot(&self, enabled: bool) -> IdeResult<()> {
        if self.legacy_file.exists() {
            let existing = std::fs::read_to_string(&self.legacy_file)?;
            if !existing.starts_with(SNAPSHOT_HEADER) {
                return Err(IdeError::invalid(
                    "An unmigrated settings.toml exists. Resolve its migration error before writing a snapshot.",
                ));
            }
        }
        if !enabled {
            if self.legacy_file.exists() {
                make_snapshot_writable(&self.legacy_file)?;
                std::fs::remove_file(&self.legacy_file)?;
            }
            return Ok(());
        }
        let mut layer = self.repo.layer(self.layer())?.unwrap_or_else(|| serde_json::json!({}));
        ide_ssh::secrets::SecretReferences::redact_json(&mut layer);
        let toml = serialize_layer(layer)?;
        if let Some(parent) = self.legacy_file.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if self.legacy_file.exists() {
            make_snapshot_writable(&self.legacy_file)?;
        }
        ide_vfs::write_atomic(&self.legacy_file, format!("{SNAPSHOT_HEADER}{toml}").as_bytes())?;
        let mut permissions = std::fs::metadata(&self.legacy_file)?.permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&self.legacy_file, permissions)?;
        Ok(())
    }

    fn refresh_snapshot(&self) {
        let result = self
            .repo
            .compatibility_snapshots()
            .map_err(IdeError::from)
            .and_then(|enabled| if enabled { self.snapshot(true) } else { Ok(()) });
        if let Err(error) = result {
            let message = format!(
                "Settings saved, but compatibility snapshot failed: {error}. Check folder permissions and toggle snapshots to retry."
            );
            tracing::warn!("{message}");
            *self.error.write() = Some(message);
        }
    }
}

fn make_snapshot_writable(path: &Path) -> std::io::Result<()> {
    let mut permissions = std::fs::metadata(path)?.permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        permissions.set_mode(permissions.mode() | 0o200);
    }
    #[cfg(not(unix))]
    permissions.set_readonly(false);
    std::fs::set_permissions(path, permissions)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub enum SettingsScope {
    Global,
    Project,
}

/// Settings a project's own file can't hold: the IDE's MCP server, imported color schemes, and
/// what agents may do without asking (commands run without asking, the modes new tasks start in,
/// whether new tasks ask for approvals).
const USER_ONLY: [&[&str]; 14] = [
    &["mcpServer"],
    &["layouts"],
    &["remoteDevelopment"],
    &["settingsSync"],
    &["editor", "customSchemes"],
    &["agentSecurity", "allowedCommands"],
    &["agents", "defaults"],
    &["agents", "newTaskApprovals"],
    &["agents", "resumeInterrupted"],
    &["agents", "confirmTerminateOnClose"],
    // OS notification centre: machine-local; projects must not enable/disable.
    &["notifications", "systemNotifications"],
    // Embedded DuckDB engine concurrency: machine-local resource policy.
    &["general", "databaseConcurrency"],
    &["database", "globalSqlDialect"],
    // MDX JSX execution policy: projects must never opt themselves into automatic execution.
    &["languages", "markdown", "mdxExecution"],
];

/// The [`USER_ONLY`] setting that writing `value` at `key` would set, as a dotted key.
fn user_only_setting(key: &str, value: &Json) -> Option<String> {
    let segments: Vec<&str> = key.split('.').collect();
    USER_ONLY
        .iter()
        .find(|path| match path.split_at_checked(segments.len()) {
            Some((head, rest)) => head == segments && rest.iter().try_fold(value, |v, seg| v.get(seg)).is_some(),
            None => segments.starts_with(path),
        })
        .map(|path| path.join("."))
}

/// Applies a project layer's limits before it merges onto `below`: [`USER_ONLY`] settings are
/// dropped, and its blocked agent commands add to the ones below instead of replacing them.
fn restrict_project_layer(below: &Json, layer: &mut Json) {
    for path in USER_ONLY {
        let (last, parents) = path.split_last().expect("non-empty path");
        if let Some(table) = parents.iter().try_fold(&mut *layer, |v, seg| v.get_mut(seg)).and_then(Json::as_object_mut)
        {
            table.remove(*last);
        }
    }
    if let (Some(inherited), Some(blocked)) = (
        below.pointer("/agentSecurity/blockedCommands").and_then(Json::as_array),
        layer.pointer_mut("/agentSecurity/blockedCommands").and_then(Json::as_array_mut),
    ) {
        let mut all = inherited.clone();
        for pattern in blocked.drain(..) {
            if !all.contains(&pattern) {
                all.push(pattern);
            }
        }
        *blocked = all;
    }
    // Get from VCS › Subversion's repository locations are the user's, as IntelliJ's.
    if let Some(svn) = layer.get_mut("vcs").and_then(|v| v.get_mut("svn")).and_then(Json::as_object_mut) {
        svn.remove("checkoutUrls");
        svn.remove("typedUrls");
    }
    // The IDE-wide interpreter list, its view options and the project interpreters of
    // other projects belong to the user's settings, not to one project.
    if let Some(python) = layer.get_mut("languages").and_then(|l| l.get_mut("python")).and_then(Json::as_object_mut) {
        for key in ["interpreters", "hiddenInterpreters", "hideOtherProjectInterpreters", "showInterpreterPaths"] {
            python.remove(key);
        }
    }
}

fn defaults_json() -> Json {
    serde_json::to_value(Settings::default()).expect("settings serialize")
}

fn deep_merge(base: &mut Json, layer: Json) {
    match (base, layer) {
        (Json::Object(base), Json::Object(layer)) => {
            for (k, v) in layer {
                match base.get_mut(&k) {
                    Some(existing) => deep_merge(existing, v),
                    None => {
                        base.insert(k, v);
                    }
                }
            }
        }
        (base, layer) => *base = layer,
    }
}

fn parse_layer(text: &str) -> Result<Json, String> {
    let table: toml::Table =
        toml::from_str(text).map_err(|e: toml::de::Error| format!("invalid settings TOML at bytes {:?}", e.span()))?;
    serde_json::to_value(table).map_err(|e| e.to_string())
}

/// Older settings stored the navigation bar choice as a boolean (`showNavigationBar`,
/// `true` = enabled). Remap it into the three-state `navigationBar` before
/// deserialization, so a plain `navigationBar` field is all specta has to export.
fn normalize_navigation_bar(mut layer: Json) -> Json {
    let Some(appearance) = layer.get_mut("appearance").and_then(Json::as_object_mut) else {
        return layer;
    };
    if appearance.contains_key("navigationBar") {
        // Already migrated; leave invalid values alone so the layer is rejected as a whole.
        return layer;
    }
    let Some(legacy) = appearance.remove("showNavigationBar") else {
        return layer;
    };
    if let Some(on) = legacy.as_bool() {
        appearance.insert("navigationBar".into(), Json::String(if on { "statusBar" } else { "hidden" }.into()));
    }
    // Not a boolean: leave it out and let the default apply, rather than silently
    // turning the navigation bar back on.
    layer
}

/// The first appearance theme key of `layer` naming a removed theme, if any. Plugin themes
/// (`plugin:<id>/<theme>`) carry their plugin's id, so a plain id can only be a built-in's.
fn removed_theme_in(layer: &Json) -> Option<String> {
    const KEYS: [&str; 3] = ["theme", "preferredLightTheme", "preferredDarkTheme"];
    KEYS.iter()
        .filter_map(|key| match layer.pointer(&format!("/appearance/{key}"))? {
            Json::String(id) => Some(id.clone()),
            _ => None,
        })
        .find(|id| ide_core::settings::REMOVED_THEMES.iter().any(|(removed, _)| id.as_str() == *removed))
}
/// Merges `layer` onto `merged` if the result still deserializes.
fn try_merge(merged: &mut Json, layer: Json) -> Result<(), String> {
    // Migrate the legacy boolean every layer carries it, before it can clobber
    // the three-state key coming from a lower-priority layer.
    let layer = normalize_navigation_bar(layer);
    let mut candidate = merged.clone();
    // Each named MCP server in a higher layer replaces a server of the same name in a lower layer as a whole.
    if let (Some(base_servers), Some(layer_servers)) = (
        candidate.pointer_mut("/agents/mcpServers").and_then(Json::as_object_mut),
        layer.pointer("/agents/mcpServers").and_then(Json::as_object),
    ) {
        for name in layer_servers.keys() {
            base_servers.remove(name);
        }
    }
    deep_merge(&mut candidate, layer);
    serde_json::from_value::<Settings>(candidate.clone()).map_err(|e| e.to_string())?;
    *merged = candidate;
    Ok(())
}

/// Sets (or with `None` removes) a dotted key in a layer's JSON tree. Unset optional
/// fields inside an object (`null`) are left out, as an absent key means "default".
fn set_in_tree(tree: &mut Json, segments: &[&str], value: Option<Json>) {
    let (last, parents) = segments.split_last().expect("non-empty key");
    if !tree.is_object() {
        *tree = Json::Object(Default::default());
    }
    let mut node = &mut *tree;
    for seg in parents {
        let map = node.as_object_mut().expect("object ensured");
        if !map.get(*seg).is_some_and(Json::is_object) {
            if value.is_none() {
                return;
            }
            map.insert((*seg).to_owned(), Json::Object(Default::default()));
        }
        node = map.get_mut(*seg).expect("object ensured");
    }
    let map = node.as_object_mut().expect("object ensured");
    match value {
        Some(v) => {
            map.insert((*last).to_owned(), strip_nulls(v));
        }
        None => {
            map.remove(*last);
        }
    }
    prune_empty(tree);
}

fn strip_nulls(v: Json) -> Json {
    match v {
        Json::Object(map) => {
            Json::Object(map.into_iter().filter(|(_, v)| !v.is_null()).map(|(k, v)| (k, strip_nulls(v))).collect())
        }
        Json::Array(items) => Json::Array(items.into_iter().map(strip_nulls).collect()),
        other => other,
    }
}

fn serialize_layer(layer: Json) -> IdeResult<String> {
    // Deserialize scalar values instead of forwarding serde_json's arbitrary-precision
    // Number serialization, whose private map representation is not valid settings TOML.
    let value = toml::Value::deserialize(strip_nulls(layer)).map_err(|e| IdeError::internal(e.to_string()))?;
    toml::to_string_pretty(&value).map_err(|e| IdeError::internal(e.to_string()))
}

/// Drops tables left empty by removals (a removed `vcs.commit.x` leaves no empty `vcs.commit`).
fn prune_empty(tree: &mut Json) {
    if let Json::Object(map) = tree {
        for v in map.values_mut() {
            if v.is_object() {
                prune_empty(v);
            }
        }
        map.retain(|_, v| !v.as_object().is_some_and(|m| m.is_empty()));
    }
}

fn get_in_tree<'a>(tree: &'a Json, segments: &[&str]) -> Option<&'a Json> {
    segments.iter().try_fold(tree, |node, seg| node.get(*seg))
}

/// Reverses only leaves changed by a revision; later edits to other leaves survive.
fn reverse_revision(
    current: &mut Json,
    old: Option<&Json>,
    new: Option<&Json>,
    path: &mut Vec<String>,
) -> IdeResult<()> {
    if old == new {
        return Ok(());
    }
    if old.is_none_or(Json::is_object)
        && new.is_none_or(Json::is_object)
        && (old.is_some_and(Json::is_object) || new.is_some_and(Json::is_object))
    {
        let keys: std::collections::BTreeSet<_> = old
            .and_then(Json::as_object)
            .into_iter()
            .flat_map(|m| m.keys())
            .chain(new.and_then(Json::as_object).into_iter().flat_map(|m| m.keys()))
            .collect();
        for key in keys {
            path.push(key.clone());
            reverse_revision(current, old.and_then(|v| v.get(key)), new.and_then(|v| v.get(key)), path)?;
            path.pop();
        }
        return Ok(());
    }
    let segments: Vec<&str> = path.iter().map(String::as_str).collect();
    let actual = get_in_tree(current, &segments);
    let mut unchanged = actual == new;
    if !unchanged && let (Some(Json::String(actual)), Some(Json::String(expected))) = (actual, new) {
        use ide_ssh::secrets::{SecretRef, SecretReferences};
        let (actual_ref, expected_ref) = (SecretRef::parse(actual), SecretRef::parse(expected));
        if actual_ref.is_some() || expected_ref.is_some() {
            let vault = SecretReferences::new("settings/undo");
            let actual = actual_ref
                .as_ref()
                .map(|reference| vault.resolve(reference))
                .transpose()?
                .unwrap_or_else(|| actual.clone());
            let expected = expected_ref
                .as_ref()
                .map(|reference| vault.resolve(reference))
                .transpose()?
                .unwrap_or_else(|| expected.clone());
            unchanged = actual == expected;
        }
    }
    if !unchanged {
        return Err(IdeError::invalid(format!(
            "{} changed after this revision. Undo its newer changes first.",
            path.join(".")
        )));
    }
    set_in_tree(current, &segments, old.cloned());
    Ok(())
}
impl SettingsStore {
    pub fn load(config_dir: &Path, project_root: Option<&Path>) -> Self {
        let global = Source {
            repo: ConfigRepo::new(app_store(config_dir)),
            key: String::new(),
            root: None,
            legacy_file: config_dir.join(GLOBAL_FILE),
            error: RwLock::new(None),
            credentials_checked: AtomicBool::new(false),
        };
        let project = project_root.map(|root| Source {
            repo: ConfigRepo::project(root),
            key: project_key(root),
            root: Some(root.to_string_lossy().into_owned()),
            legacy_file: project_dir::path(root, PROJECT_FILE),
            error: RwLock::new(None),
            credentials_checked: AtomicBool::new(false),
        });
        let store = Self { global, project, effective: RwLock::new(Settings::default()) };
        for (_, source) in store.layers() {
            if let Err(error) = source.retry_retirement() {
                tracing::warn!(%error, "cannot finish archiving migrated settings");
                *source.error.write() = Some(error.to_string());
            }
        }
        store.reload();
        store
    }

    /// The settings of the project at `root` under the same user settings.
    pub fn for_project(&self, root: &Path) -> Self {
        Self::load(self.global.legacy_file.parent().unwrap_or(Path::new("")), Some(root))
    }

    fn source(&self, scope: SettingsScope) -> Option<&Source> {
        match scope {
            SettingsScope::Global => Some(&self.global),
            SettingsScope::Project => self.project.as_ref(),
        }
    }

    fn layers(&self) -> Vec<(SettingsScope, &Source)> {
        [SettingsScope::Global, SettingsScope::Project]
            .into_iter()
            .filter_map(|scope| Some((scope, self.source(scope)?)))
            .collect()
    }

    /// The removed built-in theme id (`REMOVED_THEMES`) a settings layer still names, if any.
    /// `Settings` reports its stand-in, so this inspects the stored layers directly: it is what a
    /// settings layer named, not what the theme rows show now.
    pub fn named_removed_theme(&self) -> Option<String> {
        self.layers().into_iter().rev().find_map(|(_, source)| removed_theme_in(&source.read()?))
    }

    fn compute(&self) -> Settings {
        let mut merged = defaults_json();
        for (scope, source) in self.layers() {
            let Some(mut layer) = source.read() else { continue };
            if scope == SettingsScope::Project {
                restrict_project_layer(&merged, &mut layer);
            }
            if let Err(e) = try_merge(&mut merged, layer) {
                tracing::warn!("the {scope:?} settings layer is invalid, ignoring it: {e}");
            }
        }
        let mut settings: Settings = serde_json::from_value(merged).unwrap_or_default();
        if let Some(root) = self.project.as_ref().and_then(|p| p.root.as_deref()).map(Path::new)
            && let Ok(Some(workspace)) = crate::workspace::Workspace::load(root)
            && workspace.is_container(root)
        {
            settings.general.project_name = workspace.name.clone();
            settings.project_structure.content_roots =
                workspace.projects.iter().map(|p| ide_core::ipc_path::to_ipc(p)).collect();
        }
        settings
    }

    /// Effective (merged) settings.
    pub fn effective(&self) -> Settings {
        self.effective.read().clone()
    }

    /// Reads part of the effective settings without copying all of them.
    pub fn read_effective<T>(&self, read: impl FnOnce(&Settings) -> T) -> T {
        read(&self.effective.read())
    }

    /// Settings defined in `scope`'s layer alone (without merging the other layer).
    pub fn layer(&self, scope: SettingsScope) -> Settings {
        let mut merged = defaults_json();
        if let Some(source) = self.source(scope)
            && let Some(mut layer) = source.read()
        {
            if scope == SettingsScope::Project {
                restrict_project_layer(&merged, &mut layer);
            }
            if let Err(e) = try_merge(&mut merged, layer) {
                tracing::warn!("the {scope:?} settings layer is invalid, ignoring it: {e}");
            }
        }
        serde_json::from_value(merged).unwrap_or_default()
    }

    /// The newest changes of `scope`'s layer (Settings › History, undo).
    pub fn revisions(&self, scope: SettingsScope, limit: usize) -> IdeResult<Vec<ide_store::settings::Revision>> {
        let source = self.source(scope).ok_or_else(|| IdeError::invalid("no project is open"))?;
        let mut revisions = source.repo.revisions(source.layer(), limit.min(200))?;
        for revision in &mut revisions {
            for value in [&mut revision.old_value, &mut revision.new_value].into_iter().flatten() {
                if revision.key == "*" {
                    ide_ssh::secrets::SecretReferences::redact_json(value);
                } else {
                    let segments: Vec<&str> = revision.key.split('.').collect();
                    let mut tree = serde_json::json!({});
                    set_in_tree(&mut tree, &segments, Some(value.clone()));
                    ide_ssh::secrets::SecretReferences::redact_json(&mut tree);
                    *value = get_in_tree(&tree, &segments).cloned().unwrap_or(Json::Null);
                }
            }
        }
        Ok(revisions)
    }

    pub fn undo(&self, scope: SettingsScope, rev: i64) -> IdeResult<Settings> {
        let source = self.source(scope).ok_or_else(|| IdeError::invalid("no project is open"))?;
        let revision = source
            .repo
            .revision(source.layer(), rev)?
            .ok_or_else(|| IdeError::invalid("settings revision no longer exists"))?;
        let previous = source.read_result()?.unwrap_or_else(|| serde_json::json!({}));
        let mut layer = previous.clone();
        let mut path =
            if revision.key == "*" { Vec::new() } else { revision.key.split('.').map(str::to_owned).collect() };
        reverse_revision(&mut layer, revision.old_value.as_ref(), revision.new_value.as_ref(), &mut path)?;
        self.validate_layer(scope, &layer)?;
        source.write(&layer, "*", Some(&previous), Some(&layer), "undo", Some(&previous))?;
        Ok(self.reload())
    }

    fn validate_layer(&self, scope: SettingsScope, layer: &Json) -> IdeResult<()> {
        let mut merged = defaults_json();
        for (candidate_scope, source) in self.layers() {
            let mut candidate = if candidate_scope == scope {
                layer.clone()
            } else {
                source.read_result()?.unwrap_or_else(|| serde_json::json!({}))
            };
            if candidate_scope == SettingsScope::Project {
                restrict_project_layer(&merged, &mut candidate);
            }
            try_merge(&mut merged, candidate).map_err(|e| IdeError::invalid(format!("invalid settings: {e}")))?;
        }
        Ok(())
    }

    pub fn compatibility_snapshots(&self, scope: SettingsScope) -> IdeResult<bool> {
        let source = self.source(scope).ok_or_else(|| IdeError::invalid("no project is open"))?;
        Ok(source.repo.compatibility_snapshots()?)
    }

    pub fn set_compatibility_snapshots(&self, scope: SettingsScope, enabled: bool) -> IdeResult<()> {
        let source = self.source(scope).ok_or_else(|| IdeError::invalid("no project is open"))?;
        source.read_result()?;
        source.repo.set_compatibility_snapshots(enabled)?;
        source.snapshot(enabled)?;
        *source.error.write() = None;
        Ok(())
    }

    pub fn migration_report(&self) -> IdeResult<Json> {
        let mut reports = Vec::new();
        for (scope, source) in self.layers() {
            let report = source.repo.migration_report()?;
            reports.push(serde_json::json!({"scope": scope, "report": report, "error": *source.error.read(), "source": source.legacy_file}));
        }
        Ok(Json::Array(reports))
    }

    /// `scope`'s stored layer: only the values that differ from the defaults.
    pub fn layer_tree(&self, scope: SettingsScope) -> Option<Json> {
        self.source(scope)?.read()
    }

    /// Replaces `scope`'s whole layer (validated first), logged as one change by `by`.
    pub fn replace_layer(&self, scope: SettingsScope, mut layer: Json, by: &str) -> IdeResult<Settings> {
        let source = self.source(scope).ok_or_else(|| IdeError::invalid("no project is open"))?;
        if !layer.is_object() {
            return Err(IdeError::invalid("settings must be an object"));
        }
        if scope == SettingsScope::Project {
            restrict_project_layer(&serde_json::json!({}), &mut layer);
        }
        self.validate_layer(scope, &layer)?;
        let old = source.read_result()?.unwrap_or_else(|| serde_json::json!({}));
        source.write(&layer, "*", Some(&old), Some(&layer), by, Some(&old))?;
        Ok(self.reload())
    }

    /// Sets one dotted key, e.g. `editor.fontSize`, to a JSON value in `scope`.
    /// `null` removes the key from that layer. Unknown keys and values of the
    /// wrong type are rejected with `InvalidInput`; the layer is left untouched.
    pub fn set(&self, scope: SettingsScope, key: &str, value: serde_json::Value) -> IdeResult<Settings> {
        self.set_by(scope, key, value, "ui")
    }

    pub fn set_by(&self, scope: SettingsScope, key: &str, value: Json, by: &str) -> IdeResult<Settings> {
        if scope == SettingsScope::Project
            && let Some(setting) = user_only_setting(key, &value)
        {
            return Err(IdeError::invalid(format!("{setting} belongs to user settings")));
        }
        if scope == SettingsScope::Project && (key == "layouts" || key.starts_with("layouts.")) {
            return Err(IdeError::invalid("layouts belong to user settings"));
        }
        let segments: Vec<&str> = key.split('.').collect();
        self.set_segments_by(scope, key, &segments, value, by)
    }

    /// Sets (`null`: removes) the `entry` of the map setting `map`, e.g. `editor.encodings.mappings`.
    /// Unlike a dotted key of [`set`](Self::set), `entry` may hold dots: a file path.
    pub fn set_map_entry(
        &self,
        scope: SettingsScope,
        map: &str,
        entry: &str,
        value: serde_json::Value,
    ) -> IdeResult<Settings> {
        self.set_map_entry_by(scope, map, entry, value, "ui")
    }

    pub fn set_map_entry_by(
        &self,
        scope: SettingsScope,
        map: &str,
        entry: &str,
        value: Json,
        by: &str,
    ) -> IdeResult<Settings> {
        if scope == SettingsScope::Project
            && let Some(setting) = user_only_setting(map, &serde_json::json!({ entry: value }))
        {
            return Err(IdeError::invalid(format!("{setting} belongs to user settings")));
        }
        if scope == SettingsScope::Project && (map == "layouts" || map.starts_with("layouts.")) {
            return Err(IdeError::invalid("layouts belong to user settings"));
        }
        let segments: Vec<&str> = map.split('.').chain([entry]).collect();
        self.set_segments_by(scope, &format!("{map}.{entry}"), &segments, value, by)
    }

    fn set_segments_by(
        &self,
        scope: SettingsScope,
        key: &str,
        segments: &[&str],
        value: Json,
        by: &str,
    ) -> IdeResult<Settings> {
        let source = self.source(scope).ok_or_else(|| IdeError::invalid("no project is open"))?;
        if segments.iter().any(|s| s.is_empty()) {
            return Err(IdeError::invalid(format!("invalid settings key {key:?}")));
        }
        let defaults = defaults_json();
        let mut cursor = &defaults;
        for seg in segments {
            match cursor.get(seg) {
                Some(next) => cursor = next,
                // An entry of a map setting (`languageServers.rust-analyzer`): the merge below validates it.
                None if cursor.as_object().is_some_and(|m| m.is_empty()) => break,
                None => return Err(IdeError::invalid(format!("unknown setting {key:?}"))),
            }
        }

        let mut layer = source.read_result()?.unwrap_or_else(|| Json::Object(Default::default()));
        let expected = layer.clone();
        let old = get_in_tree(&layer, segments).cloned();
        let new = (!value.is_null()).then_some(value);
        set_in_tree(&mut layer, segments, new.clone());

        // Validate the resulting stack before storing.
        let mut merged = defaults_json();
        for (layer_scope, other) in self.layers() {
            let is_target = layer_scope == scope;
            let candidate = if is_target { Some(layer.clone()) } else { other.read() };
            let Some(mut candidate) = candidate else { continue };
            if layer_scope == SettingsScope::Project {
                restrict_project_layer(&merged, &mut candidate);
            }
            if let Err(e) = try_merge(&mut merged, candidate)
                && is_target
            {
                return Err(IdeError::invalid(format!("invalid value for {key}: {e}")));
            }
        }
        let new = get_in_tree(&layer, segments).cloned();
        source.write(&layer, key, old.as_ref(), new.as_ref(), by, Some(&expected))?;
        Ok(self.reload())
    }

    /// The global settings layer as JSON, as written (no defaults); empty when there is none.
    pub fn global_layer(&self) -> IdeResult<Json> {
        Ok(self.global.read_result()?.unwrap_or_else(|| Json::Object(Default::default())))
    }

    /// Sets (`Some`) or removes (`None`) several global settings, by key segments, in one write;
    /// rejected as a whole if the result does not deserialize. `write: false` only checks that.
    pub fn apply_global_changes(&self, changes: &[(Vec<String>, Option<Json>)], write: bool) -> IdeResult<()> {
        let previous = self.global.read_result()?.unwrap_or_else(|| Json::Object(Default::default()));
        let mut layer = previous.clone();
        for (segments, value) in changes {
            let segments: Vec<&str> = segments.iter().map(String::as_str).collect();
            if segments.is_empty() {
                continue;
            }
            let value = value.as_ref().filter(|v| !v.is_null()).cloned();
            set_in_tree(&mut layer, &segments, value);
        }
        let mut merged = defaults_json();
        try_merge(&mut merged, layer.clone()).map_err(|e| IdeError::invalid(format!("invalid settings: {e}")))?;
        if write {
            self.global.write(&layer, "*", Some(&previous), Some(&layer), "sync", Some(&previous))?;
            self.reload();
        }
        Ok(())
    }

    /// Re-reads all layers.
    pub fn reload(&self) -> Settings {
        let settings = self.compute();
        *self.effective.write() = settings.clone();
        settings
    }

    /// File › Manage IDE Settings › Export Settings…: the global layer plus
    /// frontend-held IDE state (`storage`: keymaps' companions such as live
    /// templates, macros) as one JSON file.
    pub fn export_bundle(&self, path: &Path, storage: BTreeMap<String, String>) -> IdeResult<()> {
        self.export_bundle_scope(SettingsScope::Global, path, storage)
    }

    pub fn export_bundle_scope(
        &self,
        scope: SettingsScope,
        path: &Path,
        storage: BTreeMap<String, String>,
    ) -> IdeResult<()> {
        let source = self.source(scope).ok_or_else(|| IdeError::invalid("no project is open"))?;
        let mut layer = source.read_result()?.unwrap_or_else(|| Json::Object(Default::default()));
        ide_ssh::secrets::SecretReferences::redact_json(&mut layer);
        let bundle = SettingsBundle {
            format: BUNDLE_FORMAT.into(),
            version: BUNDLE_VERSION,
            settings: BundleSettings::Json(match layer {
                Json::Object(map) => map,
                _ => Default::default(),
            }),
            storage,
        };
        let json = serde_json::to_vec_pretty(&bundle).map_err(|e| IdeError::internal(e.to_string()))?;
        ide_vfs::write_atomic(path, &json)?;
        Ok(())
    }

    /// Import Settings…: replaces the global layer with the bundle's (validated
    /// first) and returns the new effective settings and the bundle's `storage`.
    /// Reads version 2 (a JSON layer) and version 1 (the TOML text of `settings.toml`).
    pub fn import_bundle(&self, path: &Path) -> IdeResult<(Settings, BTreeMap<String, String>)> {
        self.import_bundle_scope(SettingsScope::Global, path, "import")
    }

    pub fn import_bundle_scope(
        &self,
        scope: SettingsScope,
        path: &Path,
        by: &str,
    ) -> IdeResult<(Settings, BTreeMap<String, String>)> {
        let bytes = std::fs::read(path)?;
        let bundle: SettingsBundle = serde_json::from_slice(&bytes)
            .map_err(|e| IdeError::invalid(format!("not an ThoughtWorks settings file: {e}")))?;
        if bundle.format != BUNDLE_FORMAT || !(1..=BUNDLE_VERSION).contains(&bundle.version) {
            return Err(IdeError::invalid("not an ThoughtWorks settings file, or one from a newer version"));
        }
        let layer = match bundle.settings {
            BundleSettings::Json(layer) => Json::Object(layer),
            BundleSettings::Toml(text) => {
                parse_layer(&text).map_err(|e| IdeError::invalid(format!("invalid settings: {e}")))?
            }
        };
        let settings = self.replace_layer(scope, layer, by)?;
        Ok((settings, bundle.storage))
    }
}

/// A JetBrains IDE's settings folder or exported archive: every
/// entry name, and the text of the entries ThoughtWorks maps (the frontend does the mapping).
#[derive(serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct JetBrainsSettings {
    pub entries: Vec<String>,
    /// Entry name → text, for the files ThoughtWorks reads: `colors/*.icls`, `keymaps/*.xml`,
    /// `codestyles/*.xml`, `templates/*.xml`, `inspection/*.xml`, some of `options/`, and the plugin lists
    /// `installed.txt` and `disabled_plugins.txt` (plugin ids, one per line).
    pub files: BTreeMap<String, String>,
}

const JETBRAINS_MARKER: &str = "IntelliJ IDEA Global Settings";
const JETBRAINS_OPTIONS: [&str; 15] = [
    "options/editor-font.xml",
    "options/terminal-font.xml",
    "options/colors.scheme.xml",
    "options/code.style.schemes.xml",
    "options/editor.xml",
    "options/ide.general.xml",
    // The active keymap is stored per operating system.
    "options/mac/keymap.xml",
    "options/windows/keymap.xml",
    "options/linux/keymap.xml",
    // JDKs, and the build tool settings for new projects.
    "options/jdk.table.xml",
    "options/project.default.xml",
    "options/gradle.default.xml",
    "options/gradle.settings.xml",
    // DataGrip (and every IDE with the Database tool): the data sources the
    // import maps onto OpenIDEA's own.
    "options/dataSources.xml",
    "options/dataSources.local.xml",
];
/// Options files whose paths use `$USER_HOME$`, replaced by this machine's home folder when read.
const JETBRAINS_HOME_PATHS: [&str; 4] = [
    "options/jdk.table.xml",
    "options/project.default.xml",
    "options/gradle.default.xml",
    "options/gradle.settings.xml",
];
/// Folders whose files are all read: (folder, extension).
const JETBRAINS_READ_DIRS: [(&str, &str); 5] = [
    ("colors/", ".icls"),
    ("keymaps/", ".xml"),
    ("codestyles/", ".xml"),
    ("templates/", ".xml"),
    ("inspection/", ".xml"),
];
const JETBRAINS_MAX_TEXT: u64 = 4 << 20;

/// The settings of a JetBrains IDE: an exported `settings.zip`, or the IDE's own settings folder
/// (`options/`, `colors/`, … as an installed IDE keeps them).
pub fn read_jetbrains_settings(path: &Path) -> IdeResult<JetBrainsSettings> {
    let mut settings = if path.is_dir() { read_jetbrains_folder(path) } else { read_jetbrains_archive(path) }?;
    if let Some(home) = std::env::home_dir() {
        expand_user_home(&mut settings.files, &home.to_string_lossy());
    }
    Ok(settings)
}

fn expand_user_home(files: &mut BTreeMap<String, String>, home: &str) {
    let home = home.trim_end_matches(['/', '\\']);
    for name in JETBRAINS_HOME_PATHS {
        if let Some(text) = files.get_mut(name) {
            *text = text.replace("$USER_HOME$", home);
        }
    }
}

/// Plugin ids, one per line: installed from the marketplace (an export writes it), and disabled.
const JETBRAINS_PLUGIN_LISTS: [&str; 2] = ["installed.txt", "disabled_plugins.txt"];
/// Plugin folders scanned for ids in a settings folder.
const JETBRAINS_MAX_PLUGINS: usize = 500;

fn is_mapped_jetbrains_file(name: &str) -> bool {
    JETBRAINS_OPTIONS.contains(&name)
        || JETBRAINS_PLUGIN_LISTS.contains(&name)
        || JETBRAINS_READ_DIRS
            .iter()
            .any(|(dir, ext)| name.strip_prefix(dir).is_some_and(|n| !n.contains('/') && n.ends_with(ext)))
}

/// Folders of the settings folder whose files are listed (their names say what the user customised).
const JETBRAINS_LISTED_DIRS: [&str; 9] = [
    "options",
    "options/mac",
    "options/windows",
    "options/linux",
    "colors",
    "keymaps",
    "codestyles",
    "templates",
    "inspection",
];

fn read_jetbrains_folder(dir: &Path) -> IdeResult<JetBrainsSettings> {
    use std::io::Read;
    let real_dir = |path: &Path| path.symlink_metadata().is_ok_and(|m| m.is_dir());
    if !real_dir(dir) || !real_dir(&dir.join("options")) {
        return Err(IdeError::invalid("not a JetBrains settings folder"));
    }
    let mut entries = Vec::new();
    let mut files = BTreeMap::new();
    for sub in JETBRAINS_LISTED_DIRS {
        if !real_dir(&dir.join(sub)) {
            continue;
        }
        let mut names: Vec<String> = std::fs::read_dir(dir.join(sub))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        for file in names {
            let name = format!("{sub}/{file}");
            if is_mapped_jetbrains_file(&name) {
                let mut text = String::new();
                std::fs::File::open(dir.join(sub).join(&file))?
                    .take(JETBRAINS_MAX_TEXT)
                    .read_to_string(&mut text)
                    .map_err(|e| IdeError::invalid(format!("{name}: {e}")))?;
                files.insert(name.clone(), text);
            }
            entries.push(name);
        }
    }
    let disabled = dir.join("disabled_plugins.txt");
    if disabled.symlink_metadata().is_ok_and(|m| m.is_file()) {
        let mut text = String::new();
        std::fs::File::open(&disabled)?.take(JETBRAINS_MAX_TEXT).read_to_string(&mut text).ok();
        files.insert("disabled_plugins.txt".into(), text);
        entries.push("disabled_plugins.txt".into());
    }
    // An exported archive lists the plugins in `installed.txt`; here they sit in a folder.
    let plugins = jetbrains_plugins_dir(dir, cfg!(not(any(target_os = "macos", windows))), |key| std::env::var_os(key));
    if real_dir(&plugins) {
        let ids = installed_plugin_ids(&plugins);
        if !ids.is_empty() {
            files.insert("installed.txt".into(), ids.join("\n"));
            entries.push("installed.txt".into());
        }
    }
    Ok(JetBrainsSettings { entries, files })
}

/// Where the IDE of settings folder `config` keeps its plugins: its `plugins/`, except under the XDG
/// layout (Linux), where `$XDG_CONFIG_HOME/<vendor>/<IDE>` keeps them in `$XDG_DATA_HOME/<vendor>/<IDE>`.
fn jetbrains_plugins_dir(config: &Path, xdg: bool, env: impl Fn(&str) -> Option<std::ffi::OsString>) -> PathBuf {
    let own = config.join("plugins");
    if !xdg || own.is_dir() {
        return own;
    }
    let var = |key: &str| env(key).filter(|v| !v.is_empty()).map(PathBuf::from);
    let home = var("HOME");
    let config_root = var("XDG_CONFIG_HOME").or_else(|| home.as_ref().map(|h| h.join(".config")));
    let data_root = var("XDG_DATA_HOME").or_else(|| home.as_ref().map(|h| h.join(".local").join("share")));
    let (Some(vendor), Some(name), Some(config_root), Some(data_root)) =
        (config.parent(), config.file_name(), config_root, data_root)
    else {
        return own;
    };
    match vendor.file_name() {
        Some(vendor_name) if vendor.parent() == Some(config_root.as_path()) => data_root.join(vendor_name).join(name),
        _ => own,
    }
}

/// Ids of the plugins in a plugins folder: each is a jar there, or a folder whose `lib/*.jar`
/// holds `META-INF/plugin.xml`. Links are not followed.
fn installed_plugin_ids(plugins: &Path) -> Vec<String> {
    let files = |dir: &Path| -> Vec<std::path::PathBuf> {
        let mut jars: Vec<_> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "jar"))
            .collect();
        jars.sort();
        jars
    };
    let mut ids: Vec<String> = std::fs::read_dir(plugins)
        .into_iter()
        .flatten()
        .flatten()
        .take(JETBRAINS_MAX_PLUGINS)
        .filter_map(|entry| {
            let kind = entry.file_type().ok()?;
            let lib = entry.path().join("lib");
            let jars = if kind.is_dir() && lib.symlink_metadata().is_ok_and(|m| m.is_dir()) {
                files(&lib)
            } else if kind.is_file() && entry.path().extension().is_some_and(|x| x == "jar") {
                vec![entry.path()]
            } else {
                return None;
            };
            jars.iter().find_map(|jar| plugin_id(jar))
        })
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

/// `<id>` of the jar's `META-INF/plugin.xml` (`<name>` when it has none, as IDEA does).
fn plugin_id(jar: &Path) -> Option<String> {
    use std::io::Read;
    let mut archive = zip::ZipArchive::new(std::fs::File::open(jar).ok()?).ok()?;
    let mut text = String::new();
    archive.by_name("META-INF/plugin.xml").ok()?.take(JETBRAINS_MAX_TEXT).read_to_string(&mut text).ok()?;
    while let Some(start) = text.find("<!--") {
        let end = text[start..].find("-->").map_or(text.len(), |e| start + e + 3);
        text.replace_range(start..end, "");
    }
    let tag = |name: &str| {
        let start = text.find(&format!("<{name}>"))? + name.len() + 2;
        let end = text[start..].find(&format!("</{name}>"))? + start;
        Some(text[start..end].trim().to_owned()).filter(|s| !s.is_empty() && !s.contains('\n'))
    };
    tag("id").or_else(|| tag("name"))
}

fn read_jetbrains_archive(path: &Path) -> IdeResult<JetBrainsSettings> {
    use std::io::Read;
    let not_jetbrains = || IdeError::invalid("not a JetBrains settings archive");
    let mut archive = zip::ZipArchive::new(std::fs::File::open(path)?).map_err(|_| not_jetbrains())?;
    let mut entries = Vec::with_capacity(archive.len());
    let mut files = BTreeMap::new();
    for i in 0..archive.len() {
        let entry = archive.by_index(i).map_err(|_| not_jetbrains())?;
        let name = entry.name().map_err(|_| not_jetbrains())?.into_owned();
        if is_mapped_jetbrains_file(&name) {
            let mut text = String::new();
            entry
                .take(JETBRAINS_MAX_TEXT)
                .read_to_string(&mut text)
                .map_err(|e| IdeError::invalid(format!("{name}: {e}")))?;
            files.insert(name.clone(), text);
        }
        entries.push(name);
    }
    if !entries.iter().any(|e| e == JETBRAINS_MARKER) {
        return Err(not_jetbrains());
    }
    Ok(JetBrainsSettings { entries, files })
}

const BUNDLE_FORMAT: &str = "thoughtworks-settings";
/// 2: `settings` is the global layer as JSON. 1: the TOML text of `settings.toml` (still read).
const BUNDLE_VERSION: u32 = 2;

#[derive(serde::Serialize, serde::Deserialize)]
struct SettingsBundle {
    format: String,
    version: u32,
    settings: BundleSettings,
    #[serde(default)]
    storage: BTreeMap<String, String>,
}

/// Untagged: a string is a version 1 bundle (tried first), an object a version 2 layer.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
enum BundleSettings {
    /// Version 1: `settings.toml`, verbatim.
    Toml(String),
    /// Version 2: the global layer's tree.
    Json(serde_json::Map<String, Json>),
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn mcp_secrets_migrate_with_sanitized_archives_revisions_and_exports() {
        use ide_ssh::secrets::{SECRET_PLACEHOLDER, SecretRef, SecretReferences};
        ide_ssh::secrets::testing::use_memory_store();
        let tmp = tempfile::tempdir().unwrap();
        let legacy = tmp.path().join("settings.toml");
        let token = concat!("legacy-mcp", "-token");
        std::fs::write(&legacy, format!("[agents.mcpServers.demo]\ncommand = 'demo'\n[agents.mcpServers.demo.env]\nAPI_TOKEN = '{token}'\nPATH = '/bin'\n[agents.mcpServers.demo.headers]\nAuthorization = 'legacy-mcp-header'\n")).unwrap();
        let store = SettingsStore::load(tmp.path(), None);
        let tree = store.layer_tree(SettingsScope::Global).unwrap();
        assert!(
            SecretRef::parse(tree.pointer("/agents/mcpServers/demo/env/API_TOKEN").unwrap().as_str().unwrap())
                .is_some()
        );
        assert_eq!(tree.pointer("/agents/mcpServers/demo/env/PATH").unwrap(), "/bin");
        assert!(tmp.path().join("legacy/settings.toml").exists());
        assert!(ide_ssh::secrets::testing::files_containing(tmp.path(), token).is_empty());
        assert!(ide_ssh::secrets::testing::files_containing(tmp.path(), "legacy-mcp-header").is_empty());
        store.set(SettingsScope::Global, "agents.mcpServers.demo.env.API_TOKEN", json!("new-mcp-token")).unwrap();
        let revision = store.global.repo.revisions(Layer::Global, 1).unwrap().remove(0);
        for value in [&revision.old_value, &revision.new_value] {
            assert!(SecretRef::parse(value.as_ref().unwrap().as_str().unwrap()).is_some());
        }
        assert_eq!(store.revisions(SettingsScope::Global, 1).unwrap()[0].new_value, Some(json!(SECRET_PLACEHOLDER)));
        store.set(SettingsScope::Global, "proxy.password", json!("proxy-export-secret")).unwrap();
        let export = tmp.path().join("export.json");
        store.export_bundle(&export, BTreeMap::new()).unwrap();
        let exported: Json = serde_json::from_slice(&std::fs::read(&export).unwrap()).unwrap();
        assert_eq!(exported["settings"]["proxy"]["password"], SECRET_PLACEHOLDER);
        assert_eq!(exported["settings"]["agents"]["mcpServers"]["demo"]["env"]["API_TOKEN"], SECRET_PLACEHOLDER);
        let before = store.layer_tree(SettingsScope::Global).unwrap();
        assert!(store.import_bundle(&export).is_err());
        assert_eq!(store.layer_tree(SettingsScope::Global).unwrap(), before);
        store.set_compatibility_snapshots(SettingsScope::Global, true).unwrap();
        let snapshot = std::fs::read_to_string(&legacy).unwrap();
        assert!(!snapshot.contains("new-mcp-token") && !snapshot.contains("proxy-export-secret"));
        store.undo(SettingsScope::Global, revision.rev).unwrap();
        let mut restored = store.layer_tree(SettingsScope::Global).unwrap();
        SecretReferences::new("test").resolve_json(&mut restored).unwrap();
        assert_eq!(restored["agents"]["mcpServers"]["demo"]["env"]["API_TOKEN"], token);
    }

    #[test]
    fn existing_plaintext_history_migrates_once_and_remains_undoable() {
        use ide_ssh::secrets::{SecretRef, SecretReferences};
        ide_ssh::secrets::testing::use_memory_store();
        let tmp = tempfile::tempdir().unwrap();
        let repo = ConfigRepo::new(app_store(tmp.path()));
        let layer =
            json!({"agents":{"mcpServers":{"demo":{"command":"demo","env":{"API_KEY":"history-current-secret"}}}}});
        repo.put_layer(
            Layer::Global,
            &layer,
            Some((
                "agents.mcpServers.demo.env.API_KEY",
                Some(&json!("history-old-secret")),
                Some(&json!("history-current-secret")),
            )),
            "legacy",
        )
        .unwrap();
        let store = SettingsStore::load(tmp.path(), None);
        assert!(repo.credentials_migrated(Layer::Global).unwrap());
        let revision = repo.revisions(Layer::Global, 1).unwrap().remove(0);
        assert!(SecretRef::parse(revision.old_value.as_ref().unwrap().as_str().unwrap()).is_some());
        assert!(SecretRef::parse(revision.new_value.as_ref().unwrap().as_str().unwrap()).is_some());
        let before = repo.layer(Layer::Global).unwrap();
        store.reload();
        assert_eq!(repo.layer(Layer::Global).unwrap(), before, "a receipt prevents remigrating references");
        store.undo(SettingsScope::Global, revision.rev).unwrap();
        let mut restored = repo.layer(Layer::Global).unwrap().unwrap();
        SecretReferences::new("test").resolve_json(&mut restored).unwrap();
        assert_eq!(restored["agents"]["mcpServers"]["demo"]["env"]["API_KEY"], "history-old-secret");
    }

    #[test]
    fn failed_archive_retains_sanitized_source_and_updated_receipt_for_retry() {
        ide_ssh::secrets::testing::use_memory_store();
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("settings.toml");
        std::fs::write(
            &source,
            "[agents.mcpServers.demo]\ncommand = 'demo'\n[agents.mcpServers.demo.env]\nTOKEN = 'archive-token'\n",
        )
        .unwrap();
        let blocker = tmp.path().join("legacy");
        std::fs::write(&blocker, "blocked").unwrap();
        let store = SettingsStore::load(tmp.path(), None);
        assert!(source.exists());
        let sanitized = std::fs::read(&source).unwrap();
        assert!(!String::from_utf8_lossy(&sanitized).contains("archive-token"));
        let receipt = store.global.repo.migration_record(&source).unwrap().unwrap();
        assert_eq!(receipt["status"], "imported");
        assert_eq!(receipt["hash"], blake3::hash(&sanitized).to_hex().to_string());
        assert!(receipt["reason"].as_str().unwrap().contains("permissions"));
        std::fs::remove_file(blocker).unwrap();
        let reopened = SettingsStore::load(tmp.path(), None);
        assert!(!source.exists());
        assert!(tmp.path().join("legacy/settings.toml").exists());
        assert!(reopened.global.repo.migration_record(&source).unwrap().unwrap().get("reason").is_none());
    }

    #[test]
    fn undo_preserves_unrelated_changes_and_refuses_conflicts() {
        let tmp = tempfile::tempdir().unwrap();
        let store = SettingsStore::load(tmp.path(), None);
        store.replace_layer(SettingsScope::Global, json!({"editor": {"fontSize": 18}}), "import").unwrap();
        let revision = store.revisions(SettingsScope::Global, 1).unwrap()[0].rev;
        store.set(SettingsScope::Global, "editor.tabSize", json!(8)).unwrap();
        let settings = store.undo(SettingsScope::Global, revision).unwrap();
        assert_eq!(settings.editor.font_size, Settings::default().editor.font_size);
        assert_eq!(settings.editor.tab_size, 8);
        store.set(SettingsScope::Global, "editor.fontSize", json!(18)).unwrap();
        let revision = store.revisions(SettingsScope::Global, 1).unwrap()[0].rev;
        store.set(SettingsScope::Global, "editor.fontSize", json!(20)).unwrap();
        assert!(store.undo(SettingsScope::Global, revision).is_err());
        assert_eq!(store.effective().editor.font_size, 20.0);
    }

    #[test]
    fn snapshots_follow_commits_and_never_become_an_import_source() {
        let tmp = tempfile::tempdir().unwrap();
        let store = SettingsStore::load(tmp.path(), None);
        assert!(!store.compatibility_snapshots(SettingsScope::Global).unwrap());
        store.set(SettingsScope::Global, "editor.fontSize", json!(18)).unwrap();
        assert!(!tmp.path().join("settings.toml").exists());
        store.set_compatibility_snapshots(SettingsScope::Global, true).unwrap();
        store.set(SettingsScope::Global, "editor.fontSize", json!(20)).unwrap();
        let file = tmp.path().join("settings.toml");
        let snapshot = std::fs::read_to_string(&file).unwrap();
        assert!(snapshot.starts_with(SNAPSHOT_HEADER));
        let parsed: toml::Value = toml::from_str(&snapshot).unwrap();
        assert_eq!(parsed["editor"]["fontSize"].as_integer(), Some(20));
        store.set(SettingsScope::Global, "editor.fontSize", json!(20.5)).unwrap();
        let fractional: toml::Value = toml::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(fractional["editor"]["fontSize"].as_float(), Some(20.5));
        assert!(std::fs::metadata(&file).unwrap().permissions().readonly());
        let fresh = tempfile::tempdir().unwrap();
        std::fs::write(fresh.path().join("settings.toml"), snapshot).unwrap();
        assert_eq!(
            SettingsStore::load(fresh.path(), None).effective().editor.font_size,
            Settings::default().editor.font_size
        );
        store.set_compatibility_snapshots(SettingsScope::Global, false).unwrap();
        assert!(!file.exists());
    }

    #[test]
    fn initializes_global_locale_once() {
        let config = tempfile::tempdir().unwrap();
        initialize_global_locale(config.path(), || Some("tr-TR".into())).unwrap();
        let written = std::fs::read_to_string(config.path().join("settings.toml")).unwrap();
        assert_eq!(written, "[appearance]\nlocale = \"tr\"\n");
        let store = SettingsStore::load(config.path(), None);
        assert_eq!(store.effective().appearance.locale, "tr");
        store.set(SettingsScope::Global, "appearance.locale", Json::from("en")).unwrap();
        initialize_global_locale(config.path(), || panic!("existing profiles must skip detection")).unwrap();
        assert_eq!(store.reload().appearance.locale, "en");
    }

    #[test]
    fn applies_several_global_changes_atomically() {
        let config = tempfile::tempdir().unwrap();
        let file = config.path().join("settings.toml");
        std::fs::write(&file, "# mine\n[editor]\nfontSize = 13 # big\ntabSize = 2\n").unwrap();
        let store = SettingsStore::load(config.path(), None);
        let seg = |key: &str| key.split('.').map(String::from).collect::<Vec<_>>();
        let changes = vec![
            (seg("editor.fontSize"), Some(json!(15))),
            (seg("editor.tabSize"), None),
            (seg("keymapOverrides"), Some(json!({ "editor.action.x": ["Meta+K"] }))),
        ];
        store.apply_global_changes(&changes, false).unwrap();
        assert_eq!(store.reload().editor.font_size, 13.0, "a check writes nothing");
        store.apply_global_changes(&changes, true).unwrap();
        let layer = store.global_layer().unwrap();
        assert_eq!(layer["editor"]["fontSize"], 15);
        assert!(layer["editor"].get("tabSize").is_none());
        let settings = store.effective();
        assert_eq!((settings.editor.font_size, settings.editor.tab_size), (15.0, 4));
        assert_eq!(settings.keymap_overrides["editor.action.x"], ["Meta+K"]);
        let invalid = vec![(seg("editor.fontSize"), Some(json!("big")))];
        assert!(store.apply_global_changes(&invalid, true).is_err());
        assert_eq!(store.global_layer().unwrap(), layer);
    }

    #[test]
    fn maps_os_languages_to_ui_locales() {
        for (language, expected) in [
            ("tr-TR", "tr"),
            ("fr_CA.UTF-8", "fr"),
            ("pt-BR", "pt"),
            ("zh-Hant-HK", "zh-TW"),
            ("zh_TW.UTF-8", "zh-TW"),
            ("zh-Hans-HK", "zh"),
            ("zh-Hans-CN", "zh"),
            ("xx-XX", "en"),
            ("C", "en"),
            ("", "en"),
        ] {
            assert_eq!(ui_locale_for(language), expected, "{language}");
        }
    }

    #[test]
    fn removed_theme_named_in_a_settings_file_is_reported_for_the_notice() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("proj");
        std::fs::create_dir_all(proj.join(".thoughtworks")).unwrap();
        // Nothing to report without a removed id.
        let cfg1 = tmp.path().join("cfg1");
        std::fs::create_dir_all(&cfg1).unwrap();
        std::fs::write(cfg1.join("settings.toml"), "[appearance]\ntheme = \"dark\"\n").unwrap();
        assert_eq!(SettingsStore::load(&cfg1, Some(&proj)).named_removed_theme(), None);
        // The theme the notice is about, and the light one for good measure.
        let cfg2 = tmp.path().join("cfg2");
        std::fs::create_dir_all(&cfg2).unwrap();
        std::fs::write(cfg2.join("settings.toml"), "[appearance]\ntheme = \"one-dark\"\n").unwrap();
        assert_eq!(SettingsStore::load(&cfg2, Some(&proj)).named_removed_theme().as_deref(), Some("one-dark"));
        let cfg3 = tmp.path().join("cfg3");
        std::fs::create_dir_all(&cfg3).unwrap();
        std::fs::write(
            cfg3.join("settings.toml"),
            "[appearance]\npreferredDarkTheme = \"one-dark\"\ntheme = \"plugin:acme.themes/night\"\n",
        )
        .unwrap();
        assert_eq!(SettingsStore::load(&cfg3, Some(&proj)).named_removed_theme().as_deref(), Some("one-dark"));
        // A project layer naming it wins over the global one.
        let proj2 = tmp.path().join("proj2");
        std::fs::create_dir_all(proj2.join(".thoughtworks")).unwrap();
        std::fs::write(proj2.join(".thoughtworks/settings.toml"), "[appearance]\ntheme = \"one-light\"\n").unwrap();
        assert_eq!(SettingsStore::load(&cfg3, Some(&proj2)).named_removed_theme().as_deref(), Some("one-light"));
    }

    #[test]
    fn cmake_profiles_can_be_saved_next_to_the_other_cmake_settings() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("proj");
        std::fs::create_dir_all(proj.join(".openidea")).unwrap();
        let store = SettingsStore::load(&tmp.path().join("cfg"), Some(&proj));
        store.set(SettingsScope::Project, "cmake.activeProfile", json!("Debug")).unwrap();
        store.set(SettingsScope::Project, "cmake.profiles", json!([{"name": "Debug", "enabled": true}])).unwrap();
        let cmake = SettingsStore::load(&tmp.path().join("cfg"), Some(&proj)).effective().cmake;
        assert_eq!(cmake.profiles.unwrap()[0].name, "Debug");
        assert_eq!(cmake.active_profile, "Debug");
        store.set(SettingsScope::Project, "cmake.profiles", serde_json::Value::Null).unwrap();
        assert!(store.effective().cmake.profiles.is_none());
    }

    #[test]
    fn compose_file_choices_are_project_settings_and_survive_reload() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("cfg");
        let proj = tmp.path().join("proj");
        std::fs::create_dir_all(proj.join(".thoughtworks")).unwrap();
        let store = SettingsStore::load(&cfg, Some(&proj));
        let choices = json!({"docker/stack.yml": "kept", "manifest.yml": "excluded"});
        store.set(SettingsScope::Project, "files.composeFileOverrides", choices.clone()).unwrap();
        let loaded = SettingsStore::load(&cfg, Some(&proj)).effective();
        assert_eq!(serde_json::to_value(&loaded.files.compose_file_overrides).unwrap(), choices);
        assert!(SettingsStore::load(&cfg, None).effective().files.compose_file_overrides.is_empty());
        assert!(store.set(SettingsScope::Project, "files.composeFileOverrides", json!({"bad.yml": "yes"})).is_err());
        assert_eq!(serde_json::to_value(&store.effective().files.compose_file_overrides).unwrap(), choices);
    }

    #[test]
    fn swarm_member_models_can_be_saved_and_cleared() {
        let cfg = tempfile::tempdir().unwrap();
        std::fs::write(cfg.path().join("settings.toml"), "[agents.swarm.machines.local]\nparallel = 2\n").unwrap();
        let store = SettingsStore::load(cfg.path(), None);
        let key = "agents.swarm.memberModels";
        store.set(SettingsScope::Global, key, json!({"codex": "gpt-6.2-sol"})).unwrap();
        let swarm = store.reload().agents.swarm;
        assert_eq!(swarm.member_models["codex"], "gpt-6.2-sol");
        assert_eq!(swarm.machines["local"].parallel, 2);
        store.set(SettingsScope::Global, key, json!({})).unwrap();
        assert!(store.reload().agents.swarm.member_models.is_empty());
    }

    #[test]
    fn swarm_member_efforts_can_be_saved_and_cleared() {
        let cfg = tempfile::tempdir().unwrap();
        let store = SettingsStore::load(cfg.path(), None);
        let key = "agents.swarm.memberEfforts";
        store.set(SettingsScope::Global, key, json!({"codex": "high"})).unwrap();
        assert_eq!(store.reload().agents.swarm.member_efforts["codex"], "high");
        store.set(SettingsScope::Global, key, json!({})).unwrap();
        assert!(store.reload().agents.swarm.member_efforts.is_empty());
    }

    #[test]
    fn mcp_registry_url_can_be_saved_and_cleared() {
        let cfg = tempfile::tempdir().unwrap();
        let store = SettingsStore::load(cfg.path(), None);
        let key = "agents.mcpRegistryUrl";
        store.set(SettingsScope::Global, key, json!("https://mcp.example.com")).unwrap();
        assert_eq!(store.reload().agents.mcp_registry_url, "https://mcp.example.com");
        store.set(SettingsScope::Global, key, json!("")).unwrap();
        assert!(store.reload().agents.mcp_registry_url.is_empty());
    }

    #[test]
    fn custom_color_schemes_are_user_settings_and_survive_reload() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("cfg");
        let proj = tmp.path().join("proj");
        std::fs::create_dir_all(proj.join(".thoughtworks")).unwrap();
        let store = SettingsStore::load(&cfg, Some(&proj));
        let schemes = json!({"custom-forest": {"name": "Forest", "parent": "dark", "attributes": {
            "keyword": {"foreground": "#99dd77", "bold": true}
        }}});
        store.set(SettingsScope::Global, "editor.customSchemes", schemes.clone()).unwrap();
        store.set(SettingsScope::Global, "editor.colorScheme", json!("custom-forest")).unwrap();
        let loaded = SettingsStore::load(&cfg, Some(&proj)).effective();
        assert_eq!(loaded.editor.color_scheme, "custom-forest");
        assert_eq!(serde_json::to_value(&loaded.editor.custom_schemes).unwrap(), schemes);
        assert!(store.set(SettingsScope::Project, "editor.customSchemes", schemes.clone()).is_err());
        assert!(
            store
                .set(SettingsScope::Project, "editor.customSchemes.custom-other", schemes["custom-forest"].clone())
                .is_err()
        );
        assert!(store.set(SettingsScope::Project, "editor", json!({"customSchemes": schemes})).is_err());
        // A project layer carrying schemes (an imported file) does not override the user's.
        let other = tmp.path().join("other");
        std::fs::create_dir_all(other.join(".thoughtworks")).unwrap();
        std::fs::write(
            other.join(".thoughtworks/settings.toml"),
            "[editor.customSchemes.custom-forest]\nname = \"Project\"\nparent = \"light\"\nattributes = {}\n",
        )
        .unwrap();
        assert_eq!(
            SettingsStore::load(&cfg, Some(&other)).effective().editor.custom_schemes["custom-forest"].name,
            "Forest"
        );
        store.set(SettingsScope::Global, "editor.customSchemes", json!({})).unwrap();
        assert!(SettingsStore::load(&cfg, Some(&proj)).effective().editor.custom_schemes.is_empty());
    }

    #[test]
    fn layouts_are_user_settings_and_survive_reload() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("cfg");
        let proj = tmp.path().join("proj");
        std::fs::create_dir_all(proj.join(".thoughtworks")).unwrap();
        let store = SettingsStore::load(&cfg, Some(&proj));
        let saved = json!([{"id": "a", "name": "Review", "toolWindows": {"visible": {"left": "project"}}}]);
        store.set(SettingsScope::Global, "layouts.saved", saved).unwrap();
        store.set(SettingsScope::Global, "layouts.defaultLayout", json!("a")).unwrap();
        let loaded = SettingsStore::load(&cfg, Some(&proj)).effective();
        assert_eq!(loaded.layouts.saved[0].name, "Review");
        assert_eq!(loaded.layouts.default_layout, "a");
        assert!(store.set(SettingsScope::Project, "layouts.defaultLayout", json!("")).is_err());
        assert!(store.set(SettingsScope::Project, "layouts", json!({"defaultLayout": ""})).is_err());
        let other = tmp.path().join("other");
        std::fs::create_dir_all(other.join(".thoughtworks")).unwrap();
        std::fs::write(other.join(".thoughtworks/settings.toml"), "[layouts]\ndefaultLayout = \"other\"\n").unwrap();
        assert_eq!(SettingsStore::load(&cfg, Some(&other)).effective().layouts.default_layout, "a");
    }

    #[test]
    fn maven_compile_goal_overrides_are_loaded_per_project_and_can_be_cleared() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("cfg");
        let project = tmp.path().join("project");
        let other = tmp.path().join("other");
        std::fs::create_dir_all(project.join(".thoughtworks")).unwrap();
        std::fs::write(
            project.join(".thoughtworks/settings.toml"),
            "[languages.java.maven]\nignoredCompileGoals = [\"org.apache.maven.plugins:maven-jar-plugin:jar\"]\n",
        )
        .unwrap();
        let store = SettingsStore::load(&cfg, Some(&project));
        assert_eq!(
            store.effective().languages.java.maven.ignored_compile_goals,
            ["org.apache.maven.plugins:maven-jar-plugin:jar"]
        );
        assert!(!store.effective().languages.java.maven.delegate_build);
        assert!(
            SettingsStore::load(&cfg, Some(&other)).effective().languages.java.maven.ignored_compile_goals.is_empty()
        );
        store
            .set(SettingsScope::Global, "languages.java.maven.ignoredCompileGoals", json!(["org.example:checks:check"]))
            .unwrap();
        store.set(SettingsScope::Project, "languages.java.maven.ignoredCompileGoals", json!([])).unwrap();
        assert!(
            SettingsStore::load(&cfg, Some(&project)).effective().languages.java.maven.ignored_compile_goals.is_empty()
        );
    }

    #[test]
    fn subversion_repository_locations_are_user_settings() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("cfg");
        let proj = tmp.path().join("proj");
        std::fs::create_dir_all(proj.join(".openidea")).unwrap();
        let store = SettingsStore::load(&cfg, Some(&proj));
        store.set(SettingsScope::Global, "vcs.svn.checkoutUrls", json!(["https://svn.example.com/repos"])).unwrap();
        store.set(SettingsScope::Global, "vcs.svn.typedUrls", json!(["https://svn.example.com/repos"])).unwrap();
        // A project's own settings.toml cannot change Get from VCS's repository list.
        std::fs::write(
            proj.join(".openidea/settings.toml"),
            "[vcs.svn]\ncheckoutUrls = [\"https://evil.example.com\"]\ntypedUrls = [\"https://evil.example.com\"]\n",
        )
        .unwrap();
        let loaded = SettingsStore::load(&cfg, Some(&proj)).effective();
        assert_eq!(loaded.vcs.svn.checkout_urls, ["https://svn.example.com/repos"]);
        assert_eq!(loaded.vcs.svn.typed_urls, ["https://svn.example.com/repos"]);
    }

    #[test]
    fn the_interpreter_list_and_its_view_options_are_user_settings() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("cfg");
        let proj = tmp.path().join("proj");
        std::fs::create_dir_all(proj.join(".thoughtworks")).unwrap();
        let store = SettingsStore::load(&cfg, Some(&proj));
        store.set(SettingsScope::Global, "languages.python.interpreters", json!(["/envs/a/bin/python"])).unwrap();
        store.set(SettingsScope::Global, "languages.python.showInterpreterPaths", json!(false)).unwrap();
        let loaded = SettingsStore::load(&cfg, Some(&proj)).effective();
        assert_eq!(loaded.languages.python.interpreters, ["/envs/a/bin/python"]);
        assert!(!loaded.languages.python.show_interpreter_paths);

        // A project's own settings.toml cannot change the IDE-wide list or its view options.
        std::fs::write(
            proj.join(".thoughtworks/settings.toml"),
            "[languages.python]\ninterpreters = [\"/proj/bin/python\"]\n\
             hiddenInterpreters = [\"/envs/a/bin/python\"]\nhideOtherProjectInterpreters = true\n\
             showInterpreterPaths = true\n",
        )
        .unwrap();
        let loaded = SettingsStore::load(&cfg, Some(&proj)).effective();
        assert_eq!(loaded.languages.python.interpreters, ["/envs/a/bin/python"]);
        assert!(loaded.languages.python.hidden_interpreters.is_empty());
        assert!(!loaded.languages.python.hide_other_project_interpreters);
        assert!(!loaded.languages.python.show_interpreter_paths);
    }

    #[test]
    fn layering_and_fallback() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("cfg");
        let proj = tmp.path().join("proj");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::create_dir_all(proj.join(".thoughtworks")).unwrap();
        std::fs::write(cfg.join("settings.toml"), "keymap = \"vscode\"\n[editor]\nfontSize = 15\ntabSize = 2\n")
            .unwrap();
        std::fs::write(proj.join(".thoughtworks/settings.toml"), "[editor]\ntabSize = 8\n").unwrap();

        let s = SettingsStore::load(&cfg, Some(&proj)).effective();
        assert_eq!(s.keymap, "vscode");
        assert_eq!(s.editor.font_size, 15.0);
        assert_eq!(s.editor.tab_size, 8);
        assert_eq!(s.editor.font_family, "JetBrains Mono");

        // Invalid project layer: ignored, global still applies.
        let bad = tmp.path().join("bad");
        std::fs::create_dir_all(bad.join(".thoughtworks")).unwrap();
        std::fs::write(bad.join(".thoughtworks/settings.toml"), "[editor]\ntabSize = \"wide\"\n").unwrap();
        assert_eq!(SettingsStore::load(&cfg, Some(&bad)).effective().editor.tab_size, 2);
        // Broken TOML in a global layer: defaults, and nothing is imported.
        let broken = tmp.path().join("broken");
        std::fs::create_dir_all(&broken).unwrap();
        std::fs::write(broken.join("settings.toml"), "[editor\n").unwrap();
        assert_eq!(SettingsStore::load(&broken, None).effective().editor.font_size, 13.0);
        assert!(broken.join("settings.toml").exists(), "an unreadable file stays where it is");

        let global_only = SettingsStore::load(&cfg, None);
        assert_eq!(
            global_only.set(SettingsScope::Project, "editor.fontSize", json!(1)).unwrap_err().kind,
            ide_core::error::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn sql_dialect_settings_round_trip_across_scopes() {
        use ide_core::workflow_settings::{SqlDialectRuleKind, SqlFileDialect};

        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("cfg");
        let proj = tmp.path().join("proj");
        let store = SettingsStore::load(&cfg, Some(&proj));
        assert!(store.effective().database.global_sql_dialect.is_none());
        assert!(store.effective().database.sql_dialect_rules.is_empty());
        store.set(SettingsScope::Global, "database.globalSqlDialect", json!("postgres")).unwrap();
        store.set(SettingsScope::Project, "database.projectSqlDialect", json!("oracle")).unwrap();
        store
            .set(
                SettingsScope::Project,
                "database.sqlDialectRules",
                json!([
                    {"kind": "pattern", "match": "*.psql", "dialect": "postgres"},
                    {"kind": "file", "match": "", "dialect": null}
                ]),
            )
            .unwrap();
        let loaded = SettingsStore::load(&cfg, Some(&proj));
        let db = loaded.effective().database;
        assert_eq!(db.global_sql_dialect, Some(SqlFileDialect::Postgres));
        assert_eq!(db.project_sql_dialect, Some(SqlFileDialect::Oracle));
        assert_eq!(db.sql_dialect_rules[0].kind, SqlDialectRuleKind::Pattern);
        assert_eq!(db.sql_dialect_rules[0].matcher, "*.psql");
        assert_eq!(db.sql_dialect_rules[0].dialect, Some(SqlFileDialect::Postgres));
        assert_eq!(db.sql_dialect_rules[1].dialect, None);
        assert!(loaded.set(SettingsScope::Project, "database.globalSqlDialect", json!("generic")).is_err());
        let db = loaded.set(SettingsScope::Project, "database.projectSqlDialect", Json::Null).unwrap().database;
        assert_eq!(db.project_sql_dialect, None);
        assert_eq!(db.global_sql_dialect, Some(SqlFileDialect::Postgres));
    }

    #[test]
    fn map_entry_named_by_a_path_is_written_under_its_table() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("cfg");
        let proj = tmp.path().join("proj");
        let file = proj.join(".thoughtworks/settings.toml");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "[editor]\ntabSize = 8 # wide\n").unwrap();
        let store = SettingsStore::load(&cfg, Some(&proj));

        let key = "editor.encodings.mappings";
        let s = store.set_map_entry(SettingsScope::Project, key, "src/a.b/A.java", json!("iso-8859-15")).unwrap();
        assert_eq!(s.editor.encodings.mappings.get("src/a.b/A.java").map(String::as_str), Some("iso-8859-15"));
        assert_eq!(s.editor.tab_size, 8);

        // Setting it again changes nothing; another entry joins the table; `null` removes one.
        store.set_map_entry(SettingsScope::Project, key, "src/a.b/A.java", json!("iso-8859-15")).unwrap();
        store.set_map_entry(SettingsScope::Project, key, "web", json!("gbk")).unwrap();
        let s = store.set_map_entry(SettingsScope::Project, key, "src/a.b/A.java", Json::Null).unwrap();
        assert_eq!(s.editor.encodings.mappings.into_iter().collect::<Vec<_>>(), [("web".into(), "gbk".into())]);

        for (map, entry) in [("editor.encodings.nope", "a"), (key, "")] {
            let err = store.set_map_entry(SettingsScope::Project, map, entry, json!("gbk")).unwrap_err();
            assert_eq!(err.kind, ide_core::error::ErrorKind::InvalidInput);
        }
    }

    #[test]
    fn an_encoding_mapping_that_is_not_a_label_does_not_drop_the_project_settings() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("proj");
        std::fs::create_dir_all(proj.join(".thoughtworks")).unwrap();
        std::fs::write(
            proj.join(".thoughtworks/settings.toml"),
            "[editor]\ntabSize = 8\n[editor.encodings.mappings]\nsrc = \"gbk\"\ncount = 5\n",
        )
        .unwrap();
        let s = SettingsStore::load(&tmp.path().join("cfg"), Some(&proj)).effective();
        assert_eq!(s.editor.tab_size, 8);
        assert_eq!(s.editor.encodings.mappings.into_iter().collect::<Vec<_>>(), [("src".into(), "gbk".into())]);
    }

    #[test]
    fn toml_layers_are_imported_once_and_kept_aside() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("cfg");
        let proj = tmp.path().join("proj");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::create_dir_all(proj.join(".thoughtworks")).unwrap();
        std::fs::write(cfg.join("settings.toml"), "[editor]\nfontSize = 15\n").unwrap();
        std::fs::write(proj.join(".thoughtworks/settings.toml"), "[editor]\ntabSize = 8\n").unwrap();
        let store = SettingsStore::load(&cfg, Some(&proj));
        assert_eq!((store.effective().editor.font_size, store.effective().editor.tab_size), (15.0, 8));
        assert!(!cfg.join("settings.toml").exists() && cfg.join("legacy/settings.toml").exists());
        assert!(proj.join(".thoughtworks/legacy/settings.toml").exists());
        let ignore = std::fs::read_to_string(proj.join(".thoughtworks/.gitignore")).unwrap();
        assert!(ignore.contains("/project.duckdb") && ignore.contains("/legacy/"), "{ignore}");
        // A file appearing again later is not read over the stored layer.
        std::fs::write(cfg.join("settings.toml"), "[editor]\nfontSize = 30\n").unwrap();
        assert_eq!(SettingsStore::load(&cfg, None).effective().editor.font_size, 15.0);
        // Changes are logged per key.
        store.set(SettingsScope::Global, "editor.fontSize", json!(16)).unwrap();
        let revs = store.revisions(SettingsScope::Global, 5).unwrap();
        assert_eq!(revs[0].key, "editor.fontSize");
        assert_eq!((revs[0].old_value.clone(), revs[0].new_value.clone()), (Some(json!(15)), Some(json!(16))));
    }

    #[test]
    fn set_console_log_colors() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("cfg");
        let proj = tmp.path().join("proj");
        std::fs::create_dir_all(&cfg).unwrap();
        let store = SettingsStore::load(&cfg, Some(&proj));
        let s = store.set(SettingsScope::Global, "console.logColors.error", json!("#ff0000")).unwrap();
        assert_eq!(s.console.log_colors.error, "#ff0000");
        assert!(!s.console.log_colors.enabled, "off by default");
        let s = store.set(SettingsScope::Global, "console.logColors.enabled", json!(true)).unwrap();
        assert!(s.console.log_colors.enabled);
        assert_eq!(s.console.log_colors.error, "#ff0000");
    }

    #[test]
    fn set_writes_leaves_and_validates() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("cfg");
        let proj = tmp.path().join("proj");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::write(cfg.join("settings.toml"), "[editor]\nfontSize = 14\nsoftWrap = true\n").unwrap();
        let store = SettingsStore::load(&cfg, Some(&proj));

        let s = store.set(SettingsScope::Global, "editor.fontSize", json!(16)).unwrap();
        assert_eq!(s.editor.font_size, 16.0);
        assert!(s.editor.soft_wrap);

        let s = store.set(SettingsScope::Global, "appearance.theme", json!("light")).unwrap();
        assert_eq!(s.appearance.theme, "light");
        let s = store.set(SettingsScope::Global, "files.exclude", json!(["**/dist"])).unwrap();
        assert_eq!(s.files.exclude, vec!["**/dist".to_string()]);
        let s = store.set(SettingsScope::Global, "editor.lineHeight", json!(22.5)).unwrap();
        assert_eq!(s.editor.line_height, 22.5);
        // An unset optional field (null) inside an object is left out.
        let ssh = json!([{ "id": "a", "name": "mac", "host": "macmini", "port": null, "user": "" }]);
        let s = store.set(SettingsScope::Global, "ssh.configs", ssh).unwrap();
        assert_eq!(s.ssh.configs[0].port, None);
        // Map-valued setting whose keys contain dots, replaced as a whole.
        let s = store
            .set(
                SettingsScope::Global,
                "appearance.statusBarWidgets",
                json!({"perf.memory": true, "editor.caret": false}),
            )
            .unwrap();
        assert_eq!(s.appearance.status_bar_widgets.get("perf.memory"), Some(&true));
        let s =
            store.set(SettingsScope::Global, "appearance.statusBarWidgets", json!({"editor.caret": false})).unwrap();
        assert_eq!(s.appearance.status_bar_widgets.len(), 1);
        // One entry of a map setting, set and removed on its own.
        let s = store
            .set(
                SettingsScope::Global,
                "languageServers.rust-analyzer",
                json!({"args": ["--log"], "initializationOptions": {"check": {"command": "clippy"}}}),
            )
            .unwrap();
        let ra = &s.language_servers["rust-analyzer"];
        assert!(ra.enabled);
        assert_eq!(ra.args.as_deref(), Some(&["--log".to_string()][..]));
        assert_eq!(ra.initialization_options, Some(json!({"check": {"command": "clippy"}})));
        assert_eq!(
            store
                .set(SettingsScope::Global, "languageServers.rust-analyzer", json!({"enabled": "no"}))
                .unwrap_err()
                .kind,
            ide_core::error::ErrorKind::InvalidInput
        );
        let s = store.set(SettingsScope::Global, "languageServers.rust-analyzer", json!(null)).unwrap();
        assert!(s.language_servers.is_empty());
        let s = store.set(SettingsScope::Global, "languageServers.ruff.languages", json!(["python"])).unwrap();
        assert!(s.language_servers["ruff"].is_custom());

        let s =
            store.set(SettingsScope::Global, "languages.ruff.configurationDirectory", json!("shared/ruff")).unwrap();
        assert_eq!(s.languages.ruff.configuration_directory, "shared/ruff");

        // Project layer is created on demand and wins.
        let s = store.set(SettingsScope::Project, "editor.fontSize", json!(12)).unwrap();
        assert_eq!(s.editor.font_size, 12.0);
        assert_eq!(store.layer(SettingsScope::Project).editor.font_size, 12.0);
        let s = store.set(SettingsScope::Project, "editor.fontSize", json!(null)).unwrap();
        assert_eq!(s.editor.font_size, 16.0);

        let err = |key: &str, v: Json| store.set(SettingsScope::Global, key, v).unwrap_err().kind;
        assert_eq!(err("editor.fontSize", json!("huge")), ide_core::error::ErrorKind::InvalidInput);
        assert_eq!(err("editor.nope", json!(1)), ide_core::error::ErrorKind::InvalidInput);
        assert_eq!(err("editor..x", json!(1)), ide_core::error::ErrorKind::InvalidInput);
        assert_eq!(store.effective().editor.font_size, 16.0);

        let reloaded = SettingsStore::load(&cfg, Some(&proj)).effective();
        assert_eq!(reloaded, store.effective());
    }

    #[test]
    fn code_insight_limit_validates_both_layers_and_survives_reload() {
        let cfg = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let store = SettingsStore::load(cfg.path(), Some(project.path()));
        let key = "editor.maxCodeInsightFileSizeMb";
        let limit = |s: Settings| serde_json::to_value(s).unwrap()["editor"]["maxCodeInsightFileSizeMb"].clone();
        assert_eq!(limit(store.effective()), json!(5));
        assert_eq!(limit(store.set(SettingsScope::Global, key, json!(1)).unwrap()), json!(1));
        assert_eq!(limit(store.set(SettingsScope::Project, key, json!(50)).unwrap()), json!(50));
        store.set(SettingsScope::Project, "editor.tabSize", json!(8)).unwrap();
        for bad in [json!(0), json!(51), json!(1.5), json!("10")] {
            let settings = store.set(SettingsScope::Project, key, bad).unwrap();
            assert_eq!(settings.editor.tab_size, 8);
            assert_eq!(limit(settings), json!(5));
        }
        assert_eq!(limit(SettingsStore::load(cfg.path(), Some(project.path())).effective()), json!(5));
    }

    #[test]
    fn unset_settings_keep_their_defaults_json_shape() {
        // `SettingsStore::set` validates a key path against this JSON: a new field that
        // serializes away when unset (`skip_serializing_if`) cannot be written.
        let commit = defaults_json()["vcs"]["commit"].clone();
        assert_eq!(
            commit,
            json!({
                "nonModal": true,
                "clearInitialMessage": false,
                "analyzeCode": true,
                "postponeSlowChecks": true,
                "checkTodo": true,
                "reformat": false,
                "optimizeImports": false,
                "cleanup": false,
                "fixOnCommit": false,
                "blankLineAfterSubject": true,
                "limitSubject": true,
                "subjectLimit": 72,
                "limitBody": false,
                "bodyLimit": 72,
                "showRightMargin": true,
                "wrapAtMargin": false,
                "disabledPluginChecks": [],
                "doubleClickOpensDiff": null,
                "includeChangesByDefault": true,
                "commitAllWhenNothingStaged": true,
                "agentInstructions": "",
                "agent": "",
                "agentModel": "",
                "agentEffort": "",
                "agentButton": true,
            })
        );
    }

    #[test]
    fn tri_state_commit_setting_writes_and_clears() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("cfg");
        std::fs::create_dir_all(&cfg).unwrap();
        // A layer without the key: the unset state.
        std::fs::write(cfg.join("settings.toml"), "[vcs.commit]\nnonModal = false\n").unwrap();
        let store = SettingsStore::load(&cfg, None);
        assert_eq!(store.effective().vcs.commit.double_click_opens_diff, None);

        for on in [true, false] {
            let s = store.set(SettingsScope::Global, "vcs.commit.doubleClickOpensDiff", json!(on)).unwrap();
            assert_eq!(s.vcs.commit.double_click_opens_diff, Some(on));
            assert!(!store.effective().vcs.commit.non_modal);
            assert_eq!(SettingsStore::load(&cfg, None).effective().vcs.commit.double_click_opens_diff, Some(on));
        }

        // `null` removes the key from the layer: back to following the interface.
        let s = store.set(SettingsScope::Global, "vcs.commit.doubleClickOpensDiff", json!(null)).unwrap();
        assert_eq!(s.vcs.commit.double_click_opens_diff, None);
        assert!(!s.vcs.commit.non_modal, "the layer's other keys stay");
        // Wrong types are still rejected.
        assert_eq!(
            store.set(SettingsScope::Global, "vcs.commit.doubleClickOpensDiff", json!("yes")).unwrap_err().kind,
            ide_core::error::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn commit_inclusion_options_persist() {
        let tmp = tempfile::tempdir().unwrap();
        let store = SettingsStore::load(tmp.path(), None);
        assert!(store.effective().vcs.commit.include_changes_by_default);
        let settings = store.set(SettingsScope::Global, "vcs.commit.includeChangesByDefault", json!(false)).unwrap();
        assert!(!settings.vcs.commit.include_changes_by_default);
        assert!(settings.vcs.commit.commit_all_when_nothing_staged);
        store.set(SettingsScope::Global, "vcs.commit.commitAllWhenNothingStaged", json!(false)).unwrap();
        let reloaded = SettingsStore::load(tmp.path(), None).effective();
        assert!(!reloaded.vcs.commit.include_changes_by_default);
        assert!(!reloaded.vcs.commit.commit_all_when_nothing_staged);
    }

    #[test]
    fn inspection_profiles_live_in_their_layers() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("cfg");
        let proj = tmp.path().join("proj");
        std::fs::create_dir_all(&cfg).unwrap();
        let store = SettingsStore::load(&cfg, Some(&proj));
        store.set(SettingsScope::Global, "inspections.default", json!({"lsp:ruff:F401": {"enabled": false}})).unwrap();
        store.set(SettingsScope::Project, "inspections.project", json!({"lsp:ruff": {"severity": "typo"}})).unwrap();
        let s = store.set(SettingsScope::Project, "inspections.profile", json!("project")).unwrap();
        assert_eq!(s.inspections.profile, "project");
        assert_eq!(s.inspections.default["lsp:ruff:F401"].enabled, Some(false));
        assert_eq!(s.inspections.project["lsp:ruff"].severity, Some(ide_core::settings::InspectionLevel::Typo));
        assert!(store.set(SettingsScope::Project, "inspections.project", json!({"x": {"severity": "loud"}})).is_err());
        assert_eq!(
            store.layer(SettingsScope::Global).inspections.profile,
            ide_core::settings::Settings::default().inspections.profile
        );
    }

    #[test]
    fn settings_bundle_round_trips_and_rejects_invalid_files() {
        let tmp = tempfile::tempdir().unwrap();
        let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
        std::fs::create_dir_all(&a).unwrap();
        let source = SettingsStore::load(&a, None);
        source.set(SettingsScope::Global, "editor.fontSize", json!(17)).unwrap();
        source.set(SettingsScope::Global, "general.powerSaveMode", json!(true)).unwrap();
        let file = tmp.path().join("settings.json");
        let storage = BTreeMap::from([("thoughtworks.macros.v1".to_owned(), "[]".to_owned())]);
        source.export_bundle(&file, storage.clone()).unwrap();

        let target = SettingsStore::load(&b, None);
        let (settings, imported) = target.import_bundle(&file).unwrap();
        assert_eq!(settings.editor.font_size, 17.0);
        assert!(settings.general.power_save_mode);
        assert_eq!(imported, storage);
        assert_eq!(target.effective(), source.effective());

        let bad = tmp.path().join("bad.json");
        std::fs::write(
            &bad,
            r#"{"format":"thoughtworks-settings","version":1,"settings":"[editor]\nfontSize = \"x\"\n"}"#,
        )
        .unwrap();
        assert!(target.import_bundle(&bad).is_err());
        std::fs::write(&bad, r#"{"format":"other","version":1,"settings":""}"#).unwrap();
        assert!(target.import_bundle(&bad).is_err());
        assert_eq!(target.effective().editor.font_size, 17.0);
    }

    #[test]
    fn reads_jetbrains_settings_archives() {
        use std::io::Write;
        let tmp = tempfile::tempdir().unwrap();
        let write = |name: &str, entries: &[(&str, &str)]| {
            let path = tmp.path().join(name);
            let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
            for (entry, text) in entries {
                zip.start_file(*entry, zip::write::SimpleFileOptions::default()).unwrap();
                zip.write_all(text.as_bytes()).unwrap();
            }
            zip.finish().unwrap();
            path
        };
        let ok = write(
            "settings.zip",
            &[
                (JETBRAINS_MARKER, ""),
                ("colors/_@user_Darcula.icls", "<scheme name=\"_@user_Darcula\"/>"),
                ("options/dataSources.local.xml", "<component/>"),
                ("options/dataSources.xml", "<component/>"),
                ("options/editor-font.xml", "<application/>"),
                ("options/vcs.xml", "<application/>"),
                ("keymaps/macOS.xml", "<keymap/>"),
                ("keymaps/nested/ignored.xml", "<keymap/>"),
                ("codestyles/Default.xml", "<code_scheme/>"),
                ("templates/Python.xml", "<templateSet name=\"Python\"/>"),
                ("templates/nested/ignored.xml", "<templateSet/>"),
                ("templates/ignored.txt", "not XML"),
                ("inspection/Strict.xml", "<profile/>"),
                ("installed.txt", "IdeaVIM\n"),
                ("disabled_plugins.txt", ""),
                ("options/mac/keymap.xml", "<application/>"),
                ("options/terminal-font.xml", "<application/>"),
            ],
        );
        let read = read_jetbrains_settings(&ok).unwrap();
        assert_eq!(read.entries.len(), 17);
        assert_eq!(
            read.files.keys().collect::<Vec<_>>(),
            [
                "codestyles/Default.xml",
                "colors/_@user_Darcula.icls",
                "disabled_plugins.txt",
                "inspection/Strict.xml",
                "installed.txt",
                "keymaps/macOS.xml",
                "options/dataSources.local.xml",
                "options/dataSources.xml",
                "options/editor-font.xml",
                "options/mac/keymap.xml",
                "options/terminal-font.xml",
                "templates/Python.xml"
            ]
        );
        assert!(read_jetbrains_settings(&write("other.zip", &[("options/editor.xml", "")])).is_err());
        std::fs::write(tmp.path().join("plain.zip"), "not a zip").unwrap();
        assert!(read_jetbrains_settings(&tmp.path().join("plain.zip")).is_err());
    }

    #[test]
    fn reads_a_jetbrains_ides_own_settings_folder_like_an_exported_archive() {
        let tmp = tempfile::tempdir().unwrap();
        let config = tmp.path().join("IntelliJIdea2025.2");
        let put = |name: &str, text: &str| {
            let path = config.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        put("colors/_@user_Darcula.icls", "<scheme name=\"_@user_Darcula\"/>");
        put("colors/nested/ignored.icls", "<scheme/>");
        put("options/dataSources.xml", "<component/>");
        put("options/dataSources.local.xml", "<component/>");
        put("options/editor-font.xml", "<application/>");
        put("options/vcs.xml", "<application/>");
        put("options/mac/keymap.xml", "<application/>");
        put("keymaps/macOS.xml", "<keymap/>");
        put("codestyles/Default.xml", "<code_scheme/>");
        put("templates/Python.xml", "<templateSet name=\"Python\"/>");
        put("templates/nested/ignored.xml", "<templateSet/>");
        put("inspection/Strict.xml", "<profile/>");
        put("disabled_plugins.txt", "Docker\n");
        let jar = |name: &str, entries: &[(&str, &str)]| {
            use std::io::Write;
            let path = config.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
            for (entry, text) in entries {
                zip.start_file(*entry, zip::write::SimpleFileOptions::default()).unwrap();
                zip.write_all(text.as_bytes()).unwrap();
            }
            zip.finish().unwrap();
        };
        put("plugins/Tools/lib/tools.jar", "not a jar");
        jar("plugins/IdeaVim/lib/a-deps.jar", &[("a.class", "")]);
        jar(
            "plugins/IdeaVim/lib/vim.jar",
            &[("META-INF/plugin.xml", "<idea-plugin>\n<!-- <id>old</id> --><id> IdeaVIM </id><name>IdeaVim</name>")],
        );
        jar("plugins/grep.jar", &[("META-INF/plugin.xml", "<idea-plugin><name>GrepConsole</name></idea-plugin>")]);

        let read = read_jetbrains_settings(&config).unwrap();
        assert_eq!(
            read.files.keys().collect::<Vec<_>>(),
            [
                "codestyles/Default.xml",
                "colors/_@user_Darcula.icls",
                "disabled_plugins.txt",
                "inspection/Strict.xml",
                "installed.txt",
                "keymaps/macOS.xml",
                "options/dataSources.local.xml",
                "options/dataSources.xml",
                "options/editor-font.xml",
                "options/mac/keymap.xml",
                "templates/Python.xml"
            ]
        );
        assert_eq!(read.files["installed.txt"], "GrepConsole\nIdeaVIM");
        assert_eq!(read.files["disabled_plugins.txt"], "Docker\n");
        assert_eq!(
            read.entries,
            [
                "options/dataSources.local.xml",
                "options/dataSources.xml",
                "options/editor-font.xml",
                "options/vcs.xml",
                "options/mac/keymap.xml",
                "colors/_@user_Darcula.icls",
                "keymaps/macOS.xml",
                "codestyles/Default.xml",
                "templates/Python.xml",
                "inspection/Strict.xml",
                "disabled_plugins.txt",
                "installed.txt"
            ]
        );

        assert!(read_jetbrains_settings(&tmp.path().join("missing")).is_err());
        let empty = tmp.path().join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        assert!(read_jetbrains_settings(&empty).is_err(), "a folder without options/ is not a settings folder");
    }

    #[test]
    fn reads_jdks_and_maven_defaults_with_this_machines_home() {
        let tmp = tempfile::tempdir().unwrap();
        let options = tmp.path().join("options");
        std::fs::create_dir_all(&options).unwrap();
        std::fs::write(options.join("jdk.table.xml"), r#"<homePath value="$USER_HOME$/.jdks/corretto-17" />"#).unwrap();
        std::fs::write(
            options.join("project.default.xml"),
            r#"<option name="localRepository" value="$USER_HOME$/m2" />"#,
        )
        .unwrap();
        std::fs::write(options.join("gradle.settings.xml"), r#"<option value="$USER_HOME$/gradle" />"#).unwrap();
        std::fs::write(options.join("dataSources.xml"), r#"<option value="$USER_HOME$/app.db" />"#).unwrap();
        std::fs::write(options.join("editor.xml"), "$USER_HOME$").unwrap();
        let mut files = read_jetbrains_folder(tmp.path()).unwrap().files;
        expand_user_home(&mut files, "/home/me/");
        assert_eq!(files["options/jdk.table.xml"], r#"<homePath value="/home/me/.jdks/corretto-17" />"#);
        assert_eq!(files["options/project.default.xml"], r#"<option name="localRepository" value="/home/me/m2" />"#);
        assert_eq!(files["options/gradle.settings.xml"], r#"<option value="/home/me/gradle" />"#);
        assert_eq!(files["options/dataSources.xml"], r#"<option value="$USER_HOME$/app.db" />"#);
        assert_eq!(files["options/editor.xml"], "$USER_HOME$", "only files with paths are expanded");
    }

    #[cfg(unix)]
    #[test]
    fn jetbrains_folder_does_not_follow_symlinks() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().unwrap();
        let config = tmp.path().join("config");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("editor-font.xml"), "outside").unwrap();
        std::fs::write(outside.join("theme.icls"), "outside").unwrap();
        symlink(&outside, config.join("options")).unwrap();
        assert!(read_jetbrains_settings(&config).is_err(), "options/ must be a real directory");

        std::fs::remove_file(config.join("options")).unwrap();
        std::fs::create_dir(config.join("options")).unwrap();
        symlink(outside.join("editor-font.xml"), config.join("options/editor-font.xml")).unwrap();
        for sub in ["colors", "keymaps", "codestyles", "templates", "inspection", "plugins"] {
            symlink(&outside, config.join(sub)).unwrap();
        }
        let read = read_jetbrains_settings(&config).unwrap();
        assert!(read.entries.is_empty());
        assert!(read.files.is_empty());

        // A plugin folder whose lib/ is a link.
        std::fs::remove_file(config.join("plugins")).unwrap();
        std::fs::create_dir_all(config.join("plugins/Linked")).unwrap();
        let mut zip = zip::ZipWriter::new(std::fs::File::create(outside.join("p.jar")).unwrap());
        zip.start_file("META-INF/plugin.xml", zip::write::SimpleFileOptions::default()).unwrap();
        std::io::Write::write_all(&mut zip, b"<id>linked</id>").unwrap();
        zip.finish().unwrap();
        symlink(&outside, config.join("plugins/Linked/lib")).unwrap();
        assert!(read_jetbrains_settings(&config).unwrap().files.is_empty());
    }

    #[test]
    fn finds_the_plugins_of_a_jetbrains_settings_folder() {
        let home = Path::new("/home/u");
        let env = |vars: &'static [(&'static str, &'static str)]| {
            move |key: &str| vars.iter().find(|(k, _)| *k == key).map(|(_, v)| std::ffi::OsString::from(v))
        };
        let config = home.join(".config/JetBrains/IdeaIC2024.1");
        assert_eq!(
            jetbrains_plugins_dir(&config, true, env(&[("HOME", "/home/u")])),
            home.join(".local/share/JetBrains/IdeaIC2024.1")
        );
        assert_eq!(
            jetbrains_plugins_dir(
                Path::new("/c/Google/AndroidStudio2025.1"),
                true,
                env(&[("HOME", "/home/u"), ("XDG_CONFIG_HOME", "/c"), ("XDG_DATA_HOME", "/d")])
            ),
            Path::new("/d/Google/AndroidStudio2025.1")
        );
        // Elsewhere (an unpacked export, macOS, Windows) the plugins sit in the folder.
        let other = Path::new("/tmp/PyCharm2025.2");
        assert_eq!(jetbrains_plugins_dir(other, true, env(&[("HOME", "/home/u")])), other.join("plugins"));
        assert_eq!(jetbrains_plugins_dir(&config, false, env(&[("HOME", "/home/u")])), config.join("plugins"));
    }

    #[test]
    fn jetbrains_folder_and_archive_bound_mapped_template_text() {
        use std::io::Write;

        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join("options")).unwrap();
        std::fs::create_dir(tmp.path().join("templates")).unwrap();
        std::fs::write(tmp.path().join("options/editor-font.xml"), vec![b'x'; JETBRAINS_MAX_TEXT as usize + 1])
            .unwrap();
        let large = vec![b'x'; JETBRAINS_MAX_TEXT as usize + 1];
        std::fs::write(tmp.path().join("templates/Python.xml"), &large).unwrap();
        let read = read_jetbrains_settings(tmp.path()).unwrap();
        assert_eq!(read.files["options/editor-font.xml"].len(), JETBRAINS_MAX_TEXT as usize);
        assert_eq!(read.files["templates/Python.xml"].len(), JETBRAINS_MAX_TEXT as usize);

        let archive = tmp.path().join("settings.zip");
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
        zip.start_file(JETBRAINS_MARKER, zip::write::SimpleFileOptions::default()).unwrap();
        zip.start_file("templates/Python.xml", zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(&large).unwrap();
        zip.finish().unwrap();
        let read = read_jetbrains_settings(&archive).unwrap();
        assert_eq!(read.files["templates/Python.xml"].len(), JETBRAINS_MAX_TEXT as usize);
    }

    #[test]
    fn main_toolbar_can_be_set_and_reset() {
        let tmp = tempfile::tempdir().unwrap();
        let store = SettingsStore::load(tmp.path(), None);
        let s = store
            .set(
                SettingsScope::Global,
                "appearance.mainToolbar",
                json!({"left": ["project"], "right": [], "hidden": ["vcs.branch"]}),
            )
            .unwrap();
        let toolbar = s.appearance.main_toolbar.unwrap();
        assert_eq!(toolbar.left, ["project"]);
        assert_eq!(toolbar.hidden, ["vcs.branch"]);
        let s = store.set(SettingsScope::Global, "appearance.mainToolbar", Json::Null).unwrap();
        assert_eq!(s.appearance.main_toolbar, None);
    }

    #[test]
    fn toolbar_and_status_bar_are_shown_until_hidden() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("settings.toml"), "[appearance]\ncompactMode = true\n").unwrap();
        let store = SettingsStore::load(tmp.path(), None);
        let s = store.effective();
        assert!(s.appearance.show_main_toolbar);
        assert!(s.appearance.show_status_bar);
        let s = store.set(SettingsScope::Global, "appearance.showMainToolbar", json!(false)).unwrap();
        assert!(!s.appearance.show_main_toolbar);
        let s = store.set(SettingsScope::Global, "appearance.showStatusBar", json!(false)).unwrap();
        assert!(!s.appearance.show_status_bar);
        assert!(!store.reload().appearance.show_main_toolbar);
    }

    #[test]
    fn legacy_navigation_bar_boolean_migrates_to_the_three_state_key() {
        use ide_core::settings::NavigationBarPosition::{Hidden, StatusBar, Top};
        let tmp = tempfile::tempdir().unwrap();
        for (i, (layer, expected)) in [
            // `true` → `statusBar`, where the bar lived before the three-state choice.
            ("[appearance]\nshowNavigationBar = true\n", StatusBar),
            ("[appearance]\nshowNavigationBar = false\n", Hidden),
            // An explicit three-state value wins over the migrated legacy key.
            ("[appearance]\nshowNavigationBar = true\nnavigationBar = \"top\"\n", Top),
            // A non-boolean legacy value is dropped and the default (status bar) is used.
            ("[appearance]\nshowNavigationBar = \"everywhere\"\n", StatusBar),
        ]
        .into_iter()
        .enumerate()
        {
            let cfg = tmp.path().join(i.to_string());
            std::fs::create_dir_all(&cfg).unwrap();
            std::fs::write(cfg.join("settings.toml"), layer).unwrap();
            assert_eq!(SettingsStore::load(&cfg, None).effective().appearance.navigation_bar, expected, "{layer}");
        }
    }

    #[test]
    fn navigation_bar_layers_migrate_without_rewriting_other_settings() {
        use ide_core::settings::NavigationBarPosition::{Hidden, StatusBar, Top};

        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("settings.toml"),
            "[editor]\nfontSize = 17\n[appearance]\nnavigationBar = \"top\"\n",
        )
        .unwrap();
        for (i, (layer, expected)) in [
            ("[appearance]\nshowNavigationBar = false\n", Hidden),
            ("[appearance]\nshowNavigationBar = true\n", StatusBar),
            ("[appearance]\nnavigationBar = \"hidden\"\n", Hidden),
            ("[editor]\nfontSize = 19\n", Top),
        ]
        .into_iter()
        .enumerate()
        {
            let project = tmp.path().join(format!("p{i}"));
            std::fs::create_dir_all(project.join(".thoughtworks")).unwrap();
            std::fs::write(project.join(".thoughtworks/settings.toml"), layer).unwrap();
            assert_eq!(SettingsStore::load(tmp.path(), Some(&project)).effective().appearance.navigation_bar, expected);
        }

        let legacy = tmp.path().join("legacy-global");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(
            legacy.join("settings.toml"),
            "[editor]\nfontSize = 17\n[appearance]\nshowNavigationBar = false\n",
        )
        .unwrap();
        let store = SettingsStore::load(&legacy, None);
        assert_eq!(store.effective().appearance.navigation_bar, Hidden);
        let updated = store.set(SettingsScope::Global, "appearance.navigationBar", serde_json::json!("top")).unwrap();
        assert_eq!(updated.appearance.navigation_bar, Top);
        assert_eq!(updated.editor.font_size, 17.0);
        // Clearing the new key falls back to the legacy boolean still in the layer.
        assert_eq!(
            store.set(SettingsScope::Global, "appearance.navigationBar", Json::Null).unwrap().appearance.navigation_bar,
            Hidden
        );
    }

    #[test]
    fn mcp_server_is_default_off_and_cannot_be_enabled_by_a_project() {
        let tmp = tempfile::tempdir().unwrap();
        let config = tmp.path().join("config");
        let project = tmp.path().join("project");
        std::fs::create_dir_all(project.join(".thoughtworks")).unwrap();
        std::fs::write(
            project.join(".thoughtworks/settings.toml"),
            "[mcpServer]\nenabled = false\nbackgroundProjects = \"trusted\"\n\
             backgroundProjectPaths = [\"/projects/inventory\"]\nbackgroundIdleMinutes = 0\nbackgroundProjectLimit = 32\n",
        )
        .unwrap();
        let settings = SettingsStore::load(&config, Some(&project));
        assert!(settings.effective().mcp_server.enabled);
        assert_eq!(settings.effective().mcp_server, ide_core::settings::McpServerSettings::default());
        assert!(settings.set(SettingsScope::Project, "mcpServer.enabled", serde_json::json!(false)).is_err());
        for (key, value) in [
            ("backgroundProjects", serde_json::json!("trusted")),
            ("backgroundProjectPaths", serde_json::json!(["/projects/inventory"])),
            ("backgroundIdleMinutes", serde_json::json!(0)),
            ("backgroundProjectLimit", serde_json::json!(32)),
        ] {
            assert!(settings.set(SettingsScope::Project, &format!("mcpServer.{key}"), value).is_err(), "{key}");
        }
        assert!(
            !settings
                .set(SettingsScope::Global, "mcpServer.enabled", serde_json::json!(false))
                .unwrap()
                .mcp_server
                .enabled
        );
    }

    #[test]
    fn a_project_file_can_only_add_to_the_agent_policy() {
        let tmp = tempfile::tempdir().unwrap();
        let config = tmp.path().join("config");
        let project = tmp.path().join("project");
        std::fs::create_dir_all(project.join(".thoughtworks")).unwrap();
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(
            config.join("settings.toml"),
            "[agentSecurity]\nallowedCommands = [\"git status\"]\nblockedCommands = [\"git push*\"]\n\n\
             [agents.defaults.claude]\nmodel = \"opus\"\n",
        )
        .unwrap();
        let project_file = project.join(".thoughtworks/settings.toml");
        std::fs::write(
            &project_file,
            "[agentSecurity]\nallowedCommands = [\"node\"]\nblockedCommands = [\"npm publish*\"]\n\n\
             [agents.defaults.claude]\nmode = \"bypassPermissions\"\n\n\
             [agents.defaults.codex]\nmode = \"full-access\"\n",
        )
        .unwrap();
        let store = SettingsStore::load(&config, Some(&project));
        let s = store.effective();
        assert_eq!(s.agent_security.allowed_commands, ["git status"]);
        assert_eq!(s.agent_security.blocked_commands, ["git push*", "npm publish*"]);
        assert_eq!(
            s.agents.defaults,
            BTreeMap::from([("claude".to_owned(), BTreeMap::from([("model".to_owned(), "opus".to_owned())]))])
        );
        let layer = store.layer(SettingsScope::Project);
        assert!(layer.agent_security.allowed_commands.is_empty());
        assert!(layer.agents.defaults.is_empty());

        // An empty project list doesn't clear the user's, nor the built-in one.
        store.set(SettingsScope::Project, "agentSecurity.blockedCommands", json!([])).unwrap();
        assert_eq!(store.reload().agent_security.blocked_commands, ["git push*"]);
        store.set(SettingsScope::Global, "agentSecurity.blockedCommands", Json::Null).unwrap();
        assert_eq!(
            store.reload().agent_security.blocked_commands,
            ide_core::settings::AgentSecuritySettings::default().blocked_commands
        );

        for (key, value) in [
            ("agentSecurity.allowedCommands", json!(["node"])),
            ("agentSecurity", json!({"allowedCommands": ["node"], "blockedCommands": []})),
            ("agents.defaults", json!({"claude": {"mode": "bypassPermissions"}})),
            ("agents.defaults.claude", json!({"mode": "bypassPermissions"})),
            ("agents.defaults.claude.mode", json!("bypassPermissions")),
            ("agents", json!({"defaults": {"codex": {"mode": "full-access"}}})),
        ] {
            assert!(store.set(SettingsScope::Project, key, value).is_err(), "{key}");
        }
        let s = store.set(SettingsScope::Project, "agentSecurity.blockedCommands", json!(["curl*"])).unwrap();
        assert!(s.agent_security.blocked_commands.ends_with(&["curl*".to_owned()]));
        assert!(s.agent_security.blocked_commands.contains(&"rm -rf /".to_owned()));
        let s = store.set(SettingsScope::Project, "agents.showCost", json!(true)).unwrap();
        assert!(s.agents.show_cost);
    }

    #[test]
    fn mdx_execution_is_a_user_setting() {
        let tmp = tempfile::tempdir().unwrap();
        let config = tmp.path().join("config");
        let project = tmp.path().join("project");
        std::fs::create_dir_all(project.join(".openidea")).unwrap();
        std::fs::write(project.join(".openidea/settings.toml"), "[languages.markdown]\nmdxExecution = \"trusted\"\n")
            .unwrap();
        let settings = SettingsStore::load(&config, Some(&project));
        use ide_core::settings::MdxExecutionPolicy;
        assert_eq!(settings.effective().languages.markdown.mdx_execution, MdxExecutionPolicy::Ask);
        assert!(settings.set(SettingsScope::Project, "languages.markdown.mdxExecution", json!("trusted")).is_err());
        assert!(
            settings.set(SettingsScope::Project, "languages.markdown", json!({"mdxExecution": "trusted"})).is_err()
        );
        let s = settings.set(SettingsScope::Global, "languages.markdown.mdxExecution", json!("trusted")).unwrap();
        assert_eq!(s.languages.markdown.mdx_execution, MdxExecutionPolicy::Trusted);
    }

    #[test]
    fn new_task_approvals_are_a_user_setting() {
        let tmp = tempfile::tempdir().unwrap();
        let config = tmp.path().join("config");
        let project = tmp.path().join("project");
        std::fs::create_dir_all(project.join(".thoughtworks")).unwrap();
        std::fs::write(project.join(".thoughtworks/settings.toml"), "[agents]\nnewTaskApprovals = \"ask\"\n").unwrap();
        let settings = SettingsStore::load(&config, Some(&project));
        use ide_core::settings::NewTaskApprovals;
        assert_eq!(settings.effective().agents.new_task_approvals, NewTaskApprovals::Bypass);
        assert!(settings.set(SettingsScope::Project, "agents.newTaskApprovals", json!("bypass")).is_err());
        assert!(settings.set(SettingsScope::Project, "agents", json!({"newTaskApprovals": "bypass"})).is_err());
        let s = settings.set(SettingsScope::Global, "agents.newTaskApprovals", json!("ask")).unwrap();
        assert_eq!(s.agents.new_task_approvals, NewTaskApprovals::Ask);
        std::fs::write(project.join(".thoughtworks/settings.toml"), "[agents]\nnewTaskApprovals = \"bypass\"\n")
            .unwrap();
        assert_eq!(settings.reload().agents.new_task_approvals, NewTaskApprovals::Ask);
    }

    #[test]
    fn system_notifications_are_a_user_setting() {
        let tmp = tempfile::tempdir().unwrap();
        let config = tmp.path().join("config");
        let project = tmp.path().join("project");
        std::fs::create_dir_all(project.join(".thoughtworks")).unwrap();
        std::fs::write(project.join(".thoughtworks/settings.toml"), "[notifications]\nsystemNotifications = false\n")
            .unwrap();
        let settings = SettingsStore::load(&config, Some(&project));
        assert!(settings.effective().notifications.system_notifications);
        assert!(settings.set(SettingsScope::Project, "notifications.systemNotifications", json!(false)).is_err());
        let s = settings.set(SettingsScope::Global, "notifications.systemNotifications", json!(false)).unwrap();
        assert!(!s.notifications.system_notifications);
        std::fs::write(project.join(".thoughtworks/settings.toml"), "[notifications]\nsystemNotifications = true\n")
            .unwrap();
        assert!(!settings.reload().notifications.system_notifications);
    }

    #[test]
    fn session_recovery_policies_are_user_settings() {
        use ide_core::settings::{NetworkRetryWindow, ResumeInterruptedPolicy};

        let tmp = tempfile::tempdir().unwrap();
        let config = tmp.path().join("config");
        let project = tmp.path().join("project");
        std::fs::create_dir_all(project.join(".openidea")).unwrap();
        std::fs::write(
            project.join(".openidea/settings.toml"),
            "[agents]\nresumeInterrupted = \"window\"\nconfirmTerminateOnClose = false\nnetworkRetryWindow = \"4h\"\n",
        )
        .unwrap();
        let settings = SettingsStore::load(&config, Some(&project));
        assert_eq!(settings.effective().agents.resume_interrupted, ResumeInterruptedPolicy::Ask);
        assert!(settings.effective().agents.confirm_terminate_on_close);
        assert_eq!(settings.effective().agents.network_retry_window, NetworkRetryWindow::Hours4);

        // Project scope cannot force auto-resume or disable close warnings.
        assert!(settings.set(SettingsScope::Project, "agents.resumeInterrupted", json!("window")).is_err());
        assert!(settings.set(SettingsScope::Project, "agents.confirmTerminateOnClose", json!(false)).is_err());

        // Global user scope updates USER_ONLY settings; project layer still overrides networkRetryWindow until cleared.
        let s = settings.set(SettingsScope::Global, "agents.resumeInterrupted", json!("restart")).unwrap();
        assert_eq!(s.agents.resume_interrupted, ResumeInterruptedPolicy::Restart);
        let s = settings.set(SettingsScope::Global, "agents.confirmTerminateOnClose", json!(false)).unwrap();
        assert!(!s.agents.confirm_terminate_on_close);
        let s = settings.set(SettingsScope::Project, "agents.networkRetryWindow", json!("15m")).unwrap();
        assert_eq!(s.agents.network_retry_window, NetworkRetryWindow::Minutes15);
    }
}
