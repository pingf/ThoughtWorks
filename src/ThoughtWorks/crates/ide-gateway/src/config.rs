use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
};

use ide_core::{IdeError, IdeResult, error::ErrorKind};
use ide_ssh::secrets::{SecretRef, SecretReferences};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use uuid::Uuid;

use crate::*;

pub(crate) type Secrets = BTreeMap<String, String>;
const MAX_CONFIG_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    version: u32,
    generation: String,
}

pub(crate) struct Storage {
    dir: PathBuf,
    /// Legacy OS keychain store used only to migrate/clean up older `keychain:...` references.
    legacy_vault: SecretReferences,
}

impl Storage {
    pub fn new(dir: PathBuf) -> Self {
        let legacy_vault = SecretReferences::new(format!("gateway/{}", dir.display()));
        Self { dir: dir.join("ide-gateway"), legacy_vault }
    }

    #[cfg(test)]
    pub(crate) fn with_vault(dir: PathBuf, vault: std::sync::Arc<dyn ide_ssh::secrets::Vault>) -> Self {
        let legacy_vault = SecretReferences::with_vault(format!("gateway/{}", dir.display()), vault);
        Self { dir: dir.join("ide-gateway"), legacy_vault }
    }

    fn lock_file(&self) -> IdeResult<File> {
        fs::create_dir_all(&self.dir)?;
        private_dir(&self.dir)?;
        let mut options = fs::OpenOptions::new();
        options.create(true).truncate(false).read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        Ok(options.open(self.dir.join("save.lock"))?)
    }

    pub fn load(&self) -> IdeResult<(GatewayConfig, Secrets)> {
        // Even the first reader creates and locks the stable inode before looking
        // for generations. A first save may be staging one without a manifest yet.
        let lock = self.lock_file()?;
        // Loading may migrate legacy generations; serialize that commit too.
        lock.lock()?;
        self.load_unlocked(true)
    }

    fn load_unlocked(&self, persist_migration: bool) -> IdeResult<(GatewayConfig, Secrets)> {
        let manifest_path = self.dir.join("current.json");
        let manifest: Manifest = match read_json(&manifest_path) {
            Ok(value) => value,
            Err(e) if e.kind == ErrorKind::NotFound => {
                let entries = match fs::read_dir(&self.dir) {
                    Ok(entries) => Some(entries),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                    Err(e) => return Err(e.into()),
                };
                if let Some(entries) = entries {
                    for entry in entries {
                        let name = entry?.file_name();
                        if Uuid::parse_str(&name.to_string_lossy()).is_ok() {
                            return Err(IdeError::invalid(
                                "gateway manifest is missing but saved generations exist; restore current.json before saving",
                            ));
                        }
                    }
                }
                return Ok((GatewayConfig::default(), Secrets::new()));
            }
            Err(e) => return Err(e),
        };
        if manifest.version != 1 || Uuid::parse_str(&manifest.generation).is_err() {
            return Err(IdeError::invalid("invalid gateway storage manifest; repair current.json before saving"));
        }
        let generation = self.dir.join(&manifest.generation);
        let mut config: GatewayConfig = read_json(&generation.join("config.json"))?;
        migrate_bindings(&mut config);
        let stored: Secrets = read_json(&generation.join("secrets.json"))?;
        let removed_providers = migrate_legacy_single_account_providers(&mut config, &stored);
        let mut secrets = Secrets::new();
        let mut migrated_legacy_refs = false;
        validate(&config)?;
        for (id, stored_value) in &stored {
            if removed_providers.contains(id) {
                continue;
            }
            if !config.providers.iter().any(|p| &p.id == id) {
                return Err(IdeError::invalid("gateway secrets do not match configuration"));
            }
            let key = if let Some(reference) = SecretRef::parse(stored_value) {
                migrated_legacy_refs = true;
                match self.legacy_vault.resolve(&reference) {
                    Ok(resolved) => resolved,
                    Err(error) => {
                        tracing::warn!(
                            provider_id = %id,
                            error = %error,
                            "gateway: unable to read legacy keychain secret; skipping so gateway configuration remains editable"
                        );
                        continue;
                    }
                }
            } else {
                stored_value.clone()
            };
            if key.is_empty() {
                return Err(IdeError::invalid("gateway secrets do not match configuration"));
            }
            validate_key(&key)?;
            secrets.insert(id.clone(), key);
        }
        private_file(&generation.join("secrets.json"))?;
        apply_flags(&mut config, &secrets);
        if persist_migration && (!removed_providers.is_empty() || migrated_legacy_refs) {
            // Persist migrated local config secrets (and any pruned duplicate Cursor/Kiro
            // providers); fall back to the in-memory migrated state if persistence fails.
            let _ = self.write_generation(&config, &secrets);
        }
        Ok((config, secrets))
    }

    pub fn save(&self, config: &GatewayConfig, secrets: &Secrets, expected: u64) -> IdeResult<()> {
        // The OS lock also protects optimistic concurrency between distinct Host instances.
        let lock = self.lock_file()?;
        lock.lock()?;
        let current = self.load_unlocked(false)?;
        if current.0.revision != expected {
            return Err(IdeError::new(
                ErrorKind::OutOfSync,
                "gateway configuration changed on disk; reload before saving",
            ));
        }
        self.write_generation(config, secrets)
    }

    fn write_generation(&self, config: &GatewayConfig, secrets: &Secrets) -> IdeResult<()> {
        if serde_json::to_vec(config).map_err(|_| IdeError::invalid("invalid configuration"))?.len() as u64
            >= MAX_CONFIG_BYTES
        {
            return Err(IdeError::invalid("configuration exceeds 8 MiB"));
        }
        let generation = Uuid::new_v4().to_string();
        let dir = self.dir.join(&generation);
        fs::create_dir(&dir)?;
        let result = (|| {
            private_dir(&dir)?;
            atomic_json(&dir.join("config.json"), config)?;
            atomic_json(&dir.join("secrets.json"), secrets)?;
            sync_dir(&dir)?;
            sync_dir(&self.dir)?;
            // One rename commits both immutable files; readers never observe a mixed pair.
            atomic_json(&self.dir.join("current.json"), &Manifest { version: 1, generation: generation.clone() })?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_dir_all(&dir);
        } else {
            // Only our UUID generations are removed; unrelated files are never touched.
            if let Ok(entries) = fs::read_dir(&self.dir) {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if name != generation && Uuid::parse_str(&name).is_ok() {
                        let old: Secrets = read_json(&entry.path().join("secrets.json")).unwrap_or_default();
                        if fs::remove_dir_all(entry.path()).is_ok() {
                            for value in old.values() {
                                if let Some(reference) = SecretRef::parse(value) {
                                    let _ = self.legacy_vault.delete(&reference);
                                }
                            }
                        }
                    }
                }
            }
        }
        result
    }
}

pub(crate) fn read_json<T: for<'a> Deserialize<'a>>(path: &Path) -> IdeResult<T> {
    let mut bytes = Vec::new();
    File::open(path)?.take(MAX_CONFIG_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_CONFIG_BYTES {
        return Err(IdeError::invalid("gateway state file exceeds size limit"));
    }
    // Parser messages can quote secret values; only report location, never contents.
    serde_json::from_slice(&bytes).map_err(|e| {
        IdeError::invalid(format!(
            "invalid gateway state file {} at line {} column {}; file preserved",
            path.display(),
            e.line(),
            e.column()
        ))
    })
}

pub(crate) fn atomic_json(path: &Path, value: &impl Serialize) -> IdeResult<()> {
    let parent = path.parent().ok_or_else(|| IdeError::invalid("missing storage directory"))?;
    let mut file = NamedTempFile::new_in(parent)?;
    private_file(file.path())?;
    serde_json::to_writer(&mut file, value).map_err(|_| IdeError::internal("cannot serialize gateway state"))?;
    file.write_all(b"\n")?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|e| IdeError::from(e.error))?;
    // A rename already committed at this point. A failed directory fsync must not
    // make the caller delete the now-referenced generation or roll back memory.
    let _ = sync_dir(parent);
    Ok(())
}

fn sync_dir(path: &Path) -> IdeResult<()> {
    #[cfg(unix)]
    File::open(path)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

pub(crate) fn private_file(path: &Path) -> IdeResult<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

pub(crate) fn private_dir(path: &Path) -> IdeResult<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

pub(crate) fn apply_flags(config: &mut GatewayConfig, secrets: &Secrets) {
    for provider in &mut config.providers {
        provider.has_api_key = secrets.contains_key(&provider.id);
    }
}

pub(crate) fn validate_key(key: &str) -> IdeResult<()> {
    if key.len() > 8192 || !key.bytes().all(|c| (33..=126).contains(&c)) {
        return Err(IdeError::invalid("API key must contain at most 8192 visible ASCII characters"));
    }
    Ok(())
}

fn identifier(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        && id != "."
        && id != ".."
}

/// Migrates legacy `"nova"` agent bindings saved before the rename to `"envision-nova"`.
pub fn migrate_bindings(config: &mut GatewayConfig) {
    // Nova HTTP Server manages its own models and no longer binds to Model Gateway.
    config.agent_bindings.retain(|b| !matches!(b.agent_id.as_str(), "nova" | "envision-nova"));
}

/// Deduplicates legacy single-account providers (Cursor / Kiro) saved before the
/// one-account-per-machine limit was enforced, cleaning up orphaned route targets,
/// broken agent bindings, and embedding references. Returns the removed provider IDs.
fn migrate_legacy_single_account_providers(config: &mut GatewayConfig, stored: &Secrets) -> HashSet<String> {
    let mut removed = HashSet::new();
    prune_duplicate_single_account(config, stored, crate::cursor::is_cursor_provider, &mut removed);
    prune_duplicate_single_account(config, stored, crate::kiro::is_kiro_provider, &mut removed);
    if removed.is_empty() {
        return removed;
    }

    for route in &mut config.routes {
        route.targets.retain(|t| !removed.contains(&t.provider_id));
    }
    config.routes.retain(|r| !r.targets.is_empty());

    config.agent_bindings.retain(|b| {
        let Some(protocol) = (match b.agent_id.as_str() {
            "claude" => Some(ModelProtocol::Anthropic),
            "codex" | "thought-agent" => Some(ModelProtocol::OpenAi),
            _ => None,
        }) else {
            return true;
        };
        if b.route_id == DYNAMIC_GATEWAY_BINDING {
            return config
                .providers
                .iter()
                .any(|p| p.enabled && p.protocol == protocol && !p.models.is_empty());
        }
        config.routes.iter().find(|r| r.id == b.route_id).is_some_and(|route| {
            route.enabled
                && route
                    .targets
                    .iter()
                    .any(|t| config.providers.iter().any(|p| p.id == t.provider_id && p.enabled && p.protocol == protocol))
        })
    });

    if config.embedding.as_ref().is_some_and(|e| removed.contains(&e.provider_id)) {
        config.embedding = None;
    }

    removed
}

fn prune_duplicate_single_account(
    config: &mut GatewayConfig,
    stored: &Secrets,
    predicate: fn(&ModelProvider) -> bool,
    removed: &mut HashSet<String>,
) {
    let matching_indices: Vec<usize> =
        config.providers.iter().enumerate().filter_map(|(i, p)| predicate(p).then_some(i)).collect();
    if matching_indices.len() <= 1 {
        return;
    }
    let keep_idx = matching_indices
        .iter()
        .copied()
        .max_by_key(|&i| {
            let p = &config.providers[i];
            let has_secret = stored.contains_key(&p.id);
            let in_enabled_route =
                config.routes.iter().any(|r| r.enabled && r.targets.iter().any(|t| t.provider_id == p.id));
            (has_secret, p.enabled, in_enabled_route, i)
        })
        .expect("matching_indices has at least 2 elements");

    let keep_id = config.providers[keep_idx].id.clone();
    config.providers.retain(|p| {
        if !predicate(p) || p.id == keep_id {
            true
        } else {
            removed.insert(p.id.clone());
            false
        }
    });
}

pub(crate) fn validate(config: &GatewayConfig) -> IdeResult<()> {
    if config.settings.port == 0 {
        return Err(IdeError::invalid("gateway port must be between 1 and 65535"));
    }
    if !(1..=3600).contains(&config.settings.timeout_seconds) {
        return Err(IdeError::invalid("gateway timeout must be between 1 and 3600 seconds"));
    }
    config.settings.proxy.validate()?;
    if config.providers.len() > 256 || config.routes.len() > 512 {
        return Err(IdeError::invalid("too many providers or routes"));
    }
    if config.providers.iter().filter(|p| crate::cursor::is_cursor_provider(p)).count() > 1 {
        return Err(IdeError::invalid(
            "only one Cursor provider can be bound at a time; unbind the existing Cursor provider first",
        ));
    }
    if config.providers.iter().filter(|p| crate::kiro::is_kiro_provider(p)).count() > 1 {
        return Err(IdeError::invalid(
            "only one Kiro provider can be bound at a time; unbind the existing Kiro provider first",
        ));
    }
    let mut ids = HashSet::new();
    for p in &config.providers {
        if !identifier(&p.id) || !ids.insert(&p.id) {
            return Err(IdeError::invalid("provider IDs must be unique URL-safe identifiers"));
        }
        let url = reqwest::Url::parse(&p.base_url).map_err(|_| IdeError::invalid("invalid provider base URL"))?;
        if !matches!(url.scheme(), "http" | "https")
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || url.port() == Some(0)
        {
            return Err(IdeError::invalid(
                "provider URL must be HTTP(S), without credentials, query, fragment, or port zero",
            ));
        }
        if p.name.len() > 512 || p.base_url.len() > 4096 || p.models.len() > 2048 {
            return Err(IdeError::invalid("provider exceeds size limits"));
        }
        let mut models = HashSet::new();
        for m in &p.models {
            if m.id.is_empty()
                || m.id.len() > 512
                || m.name.len() > 512
                || m.id.chars().any(|c| c.is_control() || c.is_whitespace())
                || m.id.split('/').any(|s| s.is_empty() || s == "." || s == "..")
                || !models.insert(&m.id)
            {
                return Err(IdeError::invalid(
                    "model IDs must be nonempty, unique, and contain no whitespace or dot path segments",
                ));
            }
            for price in [m.input_price, m.output_price, m.cache_read_price, m.cache_write_price].into_iter().flatten()
            {
                if !price.is_finite() || !(0.0..=1_000_000_000.0).contains(&price) {
                    return Err(IdeError::invalid(
                        "prices must be finite, nonnegative, and at most 1e9 per million tokens",
                    ));
                }
            }
        }
    }
    if let Some(embedding) = &config.embedding {
        validate_embedding(config, embedding)?;
    }
    ids.clear();
    for r in &config.routes {
        if !identifier(&r.id) || !ids.insert(&r.id) {
            return Err(IdeError::invalid("route IDs must be unique URL-safe identifiers"));
        }
        if r.targets.is_empty() || r.targets.len() > 64 || r.name.len() > 512 {
            return Err(IdeError::invalid("routes require 1 to 64 targets"));
        }
        let mut targets = HashSet::new();
        for t in &r.targets {
            let p = config
                .providers
                .iter()
                .find(|p| p.id == t.provider_id)
                .ok_or_else(|| IdeError::invalid("route references unknown provider"))?;
            if !p.models.iter().any(|m| m.id == t.model) {
                return Err(IdeError::invalid("route references unknown model"));
            }
            if !(1..=1_000_000).contains(&t.weight) || !targets.insert((&t.provider_id, &t.model)) {
                return Err(IdeError::invalid("route targets must be unique with weights between 1 and 1000000"));
            }
        }
    }
    let mut agents = HashSet::new();
    for b in &config.agent_bindings {
        if !matches!(b.agent_id.as_str(), "claude" | "codex" | "thought-agent")
            || !agents.insert(&b.agent_id)
        {
            return Err(IdeError::invalid("only unique claude, codex, and thought-agent bindings are supported"));
        }
        let protocol = if b.agent_id == "claude" { ModelProtocol::Anthropic } else { ModelProtocol::OpenAi };
        if b.route_id == DYNAMIC_GATEWAY_BINDING {
            let has_provider = config
                .providers
                .iter()
                .any(|p| p.enabled && p.protocol == protocol && !p.models.is_empty());
            if !has_provider {
                return Err(IdeError::invalid(format!(
                    "{} dynamic gateway binding requires at least one enabled {:?} provider with a saved model; unbind the agent before disabling or removing its last compatible provider",
                    b.agent_id, protocol
                )));
            }
            continue;
        }
        let route = config
            .routes
            .iter()
            .find(|r| r.id == b.route_id)
            .ok_or_else(|| IdeError::invalid("agent binding references unknown route"))?;
        if !route.enabled
            || !route
                .targets
                .iter()
                .any(|t| config.providers.iter().any(|p| p.id == t.provider_id && p.enabled && p.protocol == protocol))
        {
            return Err(IdeError::invalid(format!(
                "{} binding requires enabled route '{}' with at least one enabled {:?} target; unbind the agent before disabling or changing its last compatible target",
                b.agent_id, route.id, protocol
            )));
        }
    }
    Ok(())
}

pub(crate) fn validate_embedding(config: &GatewayConfig, embedding: &EmbeddingSettings) -> IdeResult<()> {
    if !embedding.consent {
        return Err(IdeError::invalid("explicit consent to send Wiki text is required"));
    }
    if !(1..=8192).contains(&embedding.dimensions) {
        return Err(IdeError::invalid("embedding dimensions must be between 1 and 8192"));
    }
    let provider = config
        .providers
        .iter()
        .find(|p| p.id == embedding.provider_id && p.enabled)
        .ok_or_else(|| IdeError::invalid("embedding provider must be enabled"))?;
    if provider.protocol != ModelProtocol::OpenAi || !provider.models.iter().any(|m| m.id == embedding.model) {
        return Err(IdeError::invalid("embedding requires a configured OpenAI-compatible model"));
    }
    if embedding.local_only {
        let url = reqwest::Url::parse(&provider.base_url).map_err(|_| IdeError::invalid("invalid provider URL"))?;
        let local = url
            .host_str()
            .and_then(|host| host.trim_matches(['[', ']']).parse::<std::net::IpAddr>().ok())
            .is_some_and(|ip| ip.is_loopback());
        if !local {
            return Err(IdeError::invalid("local-only embeddings require a literal loopback IP address"));
        }
    }
    Ok(())
}
