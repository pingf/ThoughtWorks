//! Saved passwords (SSH passwords / key passphrases by configuration id, git HTTPS
//! credentials, the HTTP proxy's, agent/MCP/plugin secrets) stored inside ThoughtWorks'
//! local encrypted vault (`~/.thoughtworks/secrets/vault.enc.json`, unlocked by
//! `~/.thoughtworks/secrets/vault.key`, both owner-only `0600` inside a `0700` directory).
//! No OS Keychain / Credential Manager / Secret Service is used.
//!
//! The file at `path` only indexes them (an id and the keys, never a secret); owner-only on Unix.
//! Older versions kept plaintext secrets in that file: they are moved into the encrypted
//! local vault on first use.

use base64::Engine as _;
use ide_core::{IdeError, IdeResult};
pub use keyring_core::{Error as StoreError, Result as StoreResult};
use parking_lot::Mutex;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

const SERVICE: &str = "ai.dishui.thoughtworks";
const MASTER_KEY_ACCOUNT: &str = "master-key-v1";
const MASTER_KEY_FILE_NAME: &str = "vault.key";
const VAULT_FILE_NAME: &str = "vault.enc.json";
const VAULT_DIR_ENV: &str = "THOUGHTWORKS_VAULT_DIR";
const VAULT_VERSION: u32 = 1;
const NONCE_LEN: usize = 12;

/// Serialises read-modify-write of the index files (several stores may share one).
static LOCK: Mutex<()> = Mutex::new(());
static VAULT_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Default user-scoped hidden directory for ThoughtWorks secrets (`~/.thoughtworks/secrets`).
pub fn default_user_vault_dir() -> PathBuf {
    if let Ok(override_dir) = std::env::var(VAULT_DIR_ENV) {
        let trimmed = override_dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    dirs::home_dir()
        .map(|home| home.join(".thoughtworks").join("secrets"))
        .unwrap_or_else(|| {
            dirs::data_local_dir()
                .unwrap_or_else(std::env::temp_dir)
                .join("ThoughtWorks")
                .join("secrets")
        })
}

/// Sets the directory that holds `vault.key` and `vault.enc.json` (the AES-256-GCM encrypted
/// credential store). Call once at startup (or in tests to isolate from `~/.thoughtworks/secrets`).
pub fn set_vault_dir(dir: impl Into<PathBuf>) {
    *VAULT_DIR.lock() = Some(dir.into());
    EnvelopeVault::global().clear_cached_master_key();
}

fn default_vault_dir() -> PathBuf {
    if let Some(dir) = VAULT_DIR.lock().clone() {
        return dir;
    }
    default_user_vault_dir()
}

fn default_vault_path() -> PathBuf {
    default_vault_dir().join(VAULT_FILE_NAME)
}

fn ensure_private_dir(dir: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

fn write_atomic_0600(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        ensure_private_dir(dir)?;
    }
    let tmp = path.with_extension(format!("{}.tmp", new_id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let result = (|| -> std::io::Result<()> {
        let mut file = options.open(&tmp)?;
        std::io::Write::write_all(&mut file, bytes)?;
        file.sync_all()?;
        std::fs::rename(&tmp, path)?;
        #[cfg(unix)]
        if let Some(parent) = path.parent() {
            let _ = std::fs::File::open(parent).and_then(|dir| dir.sync_all());
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Returns the shared credential vault (local AES-256-GCM encrypted vault in
/// `~/.thoughtworks/secrets/` in production, or the in-memory store when
/// `testing::use_memory_store()` is active).
pub fn default_vault() -> Arc<dyn Vault> {
    Arc::new(DefaultStore)
}

/// Reads the secrets of an older version's file, by key (`None`: not that format).
pub type Legacy = fn(serde_json::Value) -> Option<BTreeMap<String, String>>;

#[derive(Clone, Copy, Deserialize, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub enum LegacyPasswordAction {
    Check,
    Retry,
    RemovePlaintext,
}

/// Where the secrets are kept: the default credential store, or a stand-in in tests.
pub trait Vault: Send + Sync {
    fn available(&self) -> bool;
    fn get(&self, service: &str, key: &str) -> StoreResult<String>;
    fn set(&self, service: &str, key: &str, secret: &str) -> StoreResult<()>;
    fn delete(&self, service: &str, key: &str) -> StoreResult<()>;
}

/// Local owner-only key file (`<vault_dir>/vault.key`, mode `0600`) holding the single
/// 256-bit master key for [`EnvelopeVault`]. Never touches OS Keychain / Credential Manager.
struct FileKeyStore {
    dir_override: Option<PathBuf>,
}

impl FileKeyStore {
    fn key_path(&self) -> PathBuf {
        self.dir_override.clone().unwrap_or_else(default_vault_dir).join(MASTER_KEY_FILE_NAME)
    }

    fn is_master_slot(service: &str, key: &str) -> bool {
        service == SERVICE && key == MASTER_KEY_ACCOUNT
    }
}

impl Vault for FileKeyStore {
    fn available(&self) -> bool {
        true
    }

    fn get(&self, service: &str, key: &str) -> StoreResult<String> {
        if !Self::is_master_slot(service, key) {
            return Err(StoreError::NoEntry);
        }
        let path = self.key_path();
        match std::fs::read_to_string(&path) {
            Ok(content) => {
                let trimmed = content.trim();
                if trimmed.is_empty() {
                    Err(StoreError::NoEntry)
                } else {
                    Ok(trimmed.to_owned())
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(StoreError::NoEntry),
            Err(e) => Err(StoreError::PlatformFailure(format!("vault key read failed: {e}").into())),
        }
    }

    fn set(&self, service: &str, key: &str, secret: &str) -> StoreResult<()> {
        if !Self::is_master_slot(service, key) {
            return Err(StoreError::NoEntry);
        }
        let path = self.key_path();
        write_atomic_0600(&path, format!("{}\n", secret.trim()).as_bytes())
            .map_err(|e| StoreError::PlatformFailure(format!("vault key write failed: {e}").into()))
    }

    fn delete(&self, service: &str, key: &str) -> StoreResult<()> {
        if !Self::is_master_slot(service, key) {
            return Ok(());
        }
        let path = self.key_path();
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(StoreError::PlatformFailure(format!("vault key delete failed: {e}").into())),
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
struct EncryptedVaultDoc {
    version: u32,
    entries: BTreeMap<String, String>,
}

/// Envelope-encrypted local credential vault stored inside `~/.thoughtworks/secrets/`
/// (`vault.enc.json` + `vault.key`, both mode `0600` in a `0700` directory).
///
/// Storing all secrets inside one AES-256-GCM encrypted file unlocked by a local owner-only
/// key file avoids OS Keychain prompts completely across rebuilds, reinstalls, and headless
/// environments while keeping secrets encrypted at rest.
pub struct EnvelopeVault {
    path_override: Option<PathBuf>,
    backend: Arc<dyn Vault>,
    master_key: Mutex<Option<[u8; 32]>>,
    file_lock: Mutex<()>,
}

impl EnvelopeVault {
    pub fn with_local_dir(dir: PathBuf) -> Self {
        Self {
            path_override: Some(dir.join(VAULT_FILE_NAME)),
            backend: Arc::new(FileKeyStore { dir_override: Some(dir) }),
            master_key: Mutex::new(None),
            file_lock: Mutex::new(()),
        }
    }

    pub fn with_path_and_backend(path: PathBuf, backend: Arc<dyn Vault>) -> Self {
        Self {
            path_override: Some(path),
            backend,
            master_key: Mutex::new(None),
            file_lock: Mutex::new(()),
        }
    }

    fn clear_cached_master_key(&self) {
        *self.master_key.lock() = None;
    }

    fn global() -> &'static Self {
        static INSTANCE: OnceLock<EnvelopeVault> = OnceLock::new();
        INSTANCE.get_or_init(|| Self {
            path_override: None,
            backend: Arc::new(FileKeyStore { dir_override: None }),
            master_key: Mutex::new(None),
            file_lock: Mutex::new(()),
        })
    }

    fn path(&self) -> PathBuf {
        self.path_override.clone().unwrap_or_else(default_vault_path)
    }

    fn slot_key(service: &str, key: &str) -> String {
        format!("{service}\0{key}")
    }

    fn aad(service: &str, key: &str) -> Vec<u8> {
        format!("v{VAULT_VERSION}\0{service}\0{key}").into_bytes()
    }

    fn encrypt(master: &[u8; 32], service: &str, key: &str, plaintext: &str) -> StoreResult<String> {
        let rng = SystemRandom::new();
        let mut nonce_bytes = [0u8; NONCE_LEN];
        rng.fill(&mut nonce_bytes)
            .map_err(|_| StoreError::PlatformFailure("random nonce generation failed".into()))?;
        let unbound = UnboundKey::new(&AES_256_GCM, master)
            .map_err(|_| StoreError::PlatformFailure("invalid vault master key".into()))?;
        let sealing = LessSafeKey::new(unbound);
        let nonce = Nonce::assume_unique_for_key(nonce_bytes);
        let mut in_out = plaintext.as_bytes().to_vec();
        sealing
            .seal_in_place_append_tag(nonce, Aad::from(Self::aad(service, key)), &mut in_out)
            .map_err(|_| StoreError::PlatformFailure("vault encryption failed".into()))?;
        let mut blob = Vec::with_capacity(NONCE_LEN + in_out.len());
        blob.extend_from_slice(&nonce_bytes);
        blob.extend_from_slice(&in_out);
        Ok(base64::engine::general_purpose::STANDARD.encode(blob))
    }

    fn decrypt(master: &[u8; 32], service: &str, key: &str, encoded: &str) -> StoreResult<String> {
        let raw = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .map_err(|e| StoreError::PlatformFailure(format!("vault decode failed: {e}").into()))?;
        if raw.len() < NONCE_LEN + AES_256_GCM.tag_len() {
            return Err(StoreError::PlatformFailure("vault ciphertext truncated".into()));
        }
        let nonce = Nonce::try_assume_unique_for_key(&raw[..NONCE_LEN])
            .map_err(|_| StoreError::PlatformFailure("invalid vault nonce".into()))?;
        let unbound = UnboundKey::new(&AES_256_GCM, master)
            .map_err(|_| StoreError::PlatformFailure("invalid vault master key".into()))?;
        let opening = LessSafeKey::new(unbound);
        let mut buf = raw[NONCE_LEN..].to_vec();
        let plain = opening
            .open_in_place(nonce, Aad::from(Self::aad(service, key)), &mut buf)
            .map_err(|_| StoreError::PlatformFailure("vault decryption failed".into()))?;
        String::from_utf8(plain.to_vec())
            .map_err(|e| StoreError::PlatformFailure(format!("vault utf-8 decode failed: {e}").into()))
    }

    fn load_master_key(&self, create_if_missing: bool) -> StoreResult<[u8; 32]> {
        let mut guard = self.master_key.lock();
        if let Some(key) = *guard {
            return Ok(key);
        }
        if !self.backend.available() {
            return Err(StoreError::NoDefaultStore);
        }
        match self.backend.get(SERVICE, MASTER_KEY_ACCOUNT) {
            Ok(encoded) => {
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(encoded.trim())
                    .map_err(|e| StoreError::PlatformFailure(format!("corrupt master key: {e}").into()))?;
                let key: [u8; 32] = bytes
                    .try_into()
                    .map_err(|_| StoreError::PlatformFailure("corrupt master key length".into()))?;
                *guard = Some(key);
                Ok(key)
            }
            Err(StoreError::NoEntry) if create_if_missing => {
                let rng = SystemRandom::new();
                let mut key = [0u8; 32];
                rng.fill(&mut key)
                    .map_err(|_| StoreError::PlatformFailure("master key generation failed".into()))?;
                let encoded = base64::engine::general_purpose::STANDARD.encode(key);
                self.backend.set(SERVICE, MASTER_KEY_ACCOUNT, &encoded)?;
                *guard = Some(key);
                Ok(key)
            }
            Err(e) => Err(e),
        }
    }

    fn read_doc(&self, path: &PathBuf) -> StoreResult<EncryptedVaultDoc> {
        match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice::<EncryptedVaultDoc>(&bytes)
                .map_err(|e| StoreError::PlatformFailure(format!("vault parse failed: {e}").into())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                Ok(EncryptedVaultDoc { version: VAULT_VERSION, entries: BTreeMap::new() })
            }
            Err(e) => Err(StoreError::PlatformFailure(format!("vault read failed: {e}").into())),
        }
    }

    fn write_doc(&self, path: &PathBuf, doc: &EncryptedVaultDoc) -> StoreResult<()> {
        let bytes = serde_json::to_vec_pretty(doc)
            .map_err(|e| StoreError::PlatformFailure(format!("vault serialize failed: {e}").into()))?;
        write_atomic_0600(path, &bytes)
            .map_err(|e| StoreError::PlatformFailure(format!("vault write failed: {e}").into()))
    }

    fn is_master_key_slot(service: &str, key: &str) -> bool {
        service == SERVICE && key == MASTER_KEY_ACCOUNT
    }
}

impl Vault for EnvelopeVault {
    fn available(&self) -> bool {
        self.backend.available()
    }

    fn get(&self, service: &str, key: &str) -> StoreResult<String> {
        let _g = self.file_lock.lock();
        let path = self.path();
        let mut doc = self.read_doc(&path)?;
        let slot = Self::slot_key(service, key);
        if let Some(ciphertext) = doc.entries.get(&slot) {
            let master = self.load_master_key(false)?;
            return Self::decrypt(&master, service, key, ciphertext);
        }
        // Not in the local encrypted vault yet: transparently migrate any legacy OS Keychain item
        // once so future reinstalls only ever prompt for `master-key-v1`.
        if Self::is_master_key_slot(service, key) {
            return Err(StoreError::NoEntry);
        }
        let legacy = self.backend.get(service, key)?;
        if let Ok(master) = self.load_master_key(true)
            && let Ok(ciphertext) = Self::encrypt(&master, service, key, &legacy)
        {
            doc.version = VAULT_VERSION;
            doc.entries.insert(slot, ciphertext);
            if self.write_doc(&path, &doc).is_ok() {
                let _ = self.backend.delete(service, key);
            }
        }
        Ok(legacy)
    }

    fn set(&self, service: &str, key: &str, secret: &str) -> StoreResult<()> {
        let _g = self.file_lock.lock();
        let path = self.path();
        let mut doc = self.read_doc(&path)?;
        let master = match self.load_master_key(false) {
            Ok(key) => key,
            Err(StoreError::NoEntry) => {
                if !doc.entries.is_empty() {
                    let orphaned = path.with_extension(format!("json.orphaned-{}", new_id()));
                    tracing::warn!(
                        "credential vault master key missing; archiving unreadable vault to {}",
                        orphaned.display()
                    );
                    let _ = std::fs::rename(&path, &orphaned);
                    doc.entries.clear();
                }
                self.load_master_key(true)?
            }
            Err(e) => return Err(e),
        };
        let ciphertext = Self::encrypt(&master, service, key, secret)?;
        doc.version = VAULT_VERSION;
        doc.entries.insert(Self::slot_key(service, key), ciphertext);
        self.write_doc(&path, &doc)
    }

    fn delete(&self, service: &str, key: &str) -> StoreResult<()> {
        let _g = self.file_lock.lock();
        let path = self.path();
        let mut doc = self.read_doc(&path)?;
        if doc.entries.remove(&Self::slot_key(service, key)).is_some() {
            self.write_doc(&path, &doc)?;
            return Ok(());
        }
        if Self::is_master_key_slot(service, key) {
            return Ok(());
        }
        match self.backend.delete(service, key) {
            Ok(()) | Err(StoreError::NoEntry) => Ok(()),
            Err(e) => Err(e),
        }
    }
}

/// Default credential store: uses the local `~/.thoughtworks/secrets/` [`EnvelopeVault`]
/// in production, or the in-memory `keyring_core` store when `testing::use_memory_store()` is installed.
struct DefaultStore;

impl DefaultStore {
    fn using_memory_test_store() -> bool {
        keyring_core::get_default_store().is_some()
    }
}

impl Vault for DefaultStore {
    fn available(&self) -> bool {
        if Self::using_memory_test_store() {
            return true;
        }
        EnvelopeVault::global().available()
    }

    fn get(&self, service: &str, key: &str) -> StoreResult<String> {
        if Self::using_memory_test_store() {
            return keyring_core::Entry::new(service, key)?.get_password();
        }
        EnvelopeVault::global().get(service, key)
    }

    fn set(&self, service: &str, key: &str, secret: &str) -> StoreResult<()> {
        if Self::using_memory_test_store() {
            return keyring_core::Entry::new(service, key)?.set_password(secret);
        }
        EnvelopeVault::global().set(service, key, secret)
    }

    fn delete(&self, service: &str, key: &str) -> StoreResult<()> {
        if Self::using_memory_test_store() {
            return keyring_core::Entry::new(service, key)?.delete_credential();
        }
        EnvelopeVault::global().delete(service, key)
    }
}

pub struct SecretFile {
    path: PathBuf,
    legacy: Legacy,
    vault: Arc<dyn Vault>,
    keep_legacy_until_moved: bool,
}

/// The file's contents. `id` keeps the credentials of different data directories
/// (and of tests) apart in the one OS store.
#[derive(Serialize, Deserialize)]
struct Index {
    id: String,
    keys: BTreeSet<String>,
}

enum Stored {
    Index(Index),
    Legacy(BTreeMap<String, String>),
}

enum Contents {
    Index(Index),
    /// An older version's file that could not be moved, and why.
    Plaintext(BTreeMap<String, String>, String),
}

fn service(id: &str) -> String {
    format!("{SERVICE}/{id}")
}

fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// Runs a credential-store operation off the async runtime.
///
/// The Linux Secret Service client is blocking (`zbus`) and starts a runtime of
/// its own; calling it while a runtime already drives the current thread panics
/// with "Cannot start a runtime from within a runtime". The store may also wait
/// on an OS prompt, so run it on a plain thread when called from async code.
fn off_runtime<R: Send>(f: impl FnOnce() -> R + Send) -> R {
    if tokio::runtime::Handle::try_current().is_err() {
        return f();
    }
    std::thread::scope(|scope| match scope.spawn(f).join() {
        Ok(value) => value,
        Err(panic) => std::panic::resume_unwind(panic),
    })
}

/// An immutable local-vault credential identifier (`vault:<namespace>/<uuid>`, also
/// parsing legacy `keychain:<namespace>/<uuid>` references). Serialized configuration contains
/// this reference, never its value. New values always receive a fresh identifier so
/// a failed database/configuration commit cannot change the previous credential.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct SecretRef(String);

impl SecretRef {
    pub fn parse(value: &str) -> Option<Self> {
        let account = value.strip_prefix("vault:").or_else(|| value.strip_prefix("keychain:"))?;
        let (_, id) = account.rsplit_once('/')?;
        uuid::Uuid::parse_str(id).ok()?;
        Some(Self(value.to_owned()))
    }

    fn account(&self) -> &str {
        self.0
            .strip_prefix("vault:")
            .or_else(|| self.0.strip_prefix("keychain:"))
            .unwrap_or(&self.0)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for SecretRef {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Self::parse(&value).ok_or_else(|| serde::de::Error::custom("invalid secret vault reference"))
    }
}

/// Uses the same local encrypted vault (`~/.thoughtworks/secrets/`) as `SecretFile`, with
/// the stable application service and a namespace plus random account id per saved value.
pub struct SecretReferences {
    namespace: String,
    vault: Arc<dyn Vault>,
}

impl SecretReferences {
    pub fn new(namespace: impl Into<String>) -> Self {
        Self::with_vault(namespace, Arc::new(DefaultStore))
    }

    pub fn with_vault(namespace: impl Into<String>, vault: Arc<dyn Vault>) -> Self {
        Self { namespace: namespace.into(), vault }
    }

    pub fn store(&self, value: &str) -> IdeResult<SecretRef> {
        let account = format!("{}/{}", self.namespace, new_id());
        off_runtime(|| self.vault.set(SERVICE, &account, value))
            .map_err(|_| unavailable("cannot save secret in ~/.thoughtworks/secrets"))?;
        Ok(SecretRef(format!("vault:{account}")))
    }

    pub fn resolve(&self, reference: &SecretRef) -> IdeResult<String> {
        off_runtime(|| self.vault.get(SERVICE, reference.account()))
            .map_err(|_| unavailable("cannot read referenced secret from ~/.thoughtworks/secrets"))
    }

    pub fn delete(&self, reference: &SecretRef) -> IdeResult<()> {
        match off_runtime(|| self.vault.delete(SERVICE, reference.account())) {
            Ok(()) | Err(StoreError::NoEntry) => Ok(()),
            Err(_) => Err(unavailable("cannot remove referenced secret from ~/.thoughtworks/secrets")),
        }
    }

    /// Protects sensitive env/header values in an owned candidate document. On
    /// error the candidate is unchanged and newly created credentials are removed.
    /// Existing references are immutable, including when a later DB commit fails.
    pub fn protect_json(&self, value: &mut serde_json::Value) -> IdeResult<()> {
        let mut candidate = value.clone();
        let mut created = Vec::new();
        let result = visit_secrets(&mut candidate, false, false, &mut |text, proxy_password| {
            if text == SECRET_PLACEHOLDER {
                return Err(IdeError::invalid("secret placeholder must be replaced before importing"));
            }
            if !proxy_password && SecretRef::parse(text).is_none() && !text.is_empty() {
                let reference = self.store(text)?;
                *text = reference.as_str().to_owned();
                created.push(reference);
            }
            Ok(())
        });
        if let Err(error) = result {
            for reference in created {
                let _ = self.delete(&reference);
            }
            return Err(error);
        }
        *value = candidate;
        Ok(())
    }

    pub fn resolve_json(&self, value: &mut serde_json::Value) -> IdeResult<()> {
        visit_secrets(value, false, false, &mut |text, proxy_password| {
            if !proxy_password && let Some(reference) = SecretRef::parse(text) {
                *text = self.resolve(&reference)?;
            }
            Ok(())
        })
    }

    /// Validates an import before any settings, run configuration or data-source
    /// writes. Export placeholders are instructions to supply credentials, never
    /// literal replacement passwords. The document itself is unchanged.
    pub fn reject_placeholders(value: &mut serde_json::Value) -> IdeResult<()> {
        visit_secrets(value, false, false, &mut |text, _| {
            if text == SECRET_PLACEHOLDER {
                Err(IdeError::invalid("secret placeholder must be replaced before importing"))
            } else {
                Ok(())
            }
        })
    }

    pub fn redact_json(value: &mut serde_json::Value) {
        let _ = visit_secrets(value, false, false, &mut |text, _| {
            if !text.is_empty() {
                *text = SECRET_PLACEHOLDER.to_owned();
            }
            Ok(())
        });
    }
}

pub const SECRET_PLACEHOLDER: &str = "<secret>";

pub fn sensitive_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.contains("token") || name.contains("key") || name.contains("secret") || name == "authorization"
}

fn visit_secrets(
    value: &mut serde_json::Value,
    credentials: bool,
    proxy: bool,
    visit: &mut impl FnMut(&mut String, bool) -> IdeResult<()>,
) -> IdeResult<()> {
    match value {
        serde_json::Value::Object(map) => {
            for (name, value) in map {
                if (credentials && sensitive_name(name)) || (proxy && name == "password") {
                    if let serde_json::Value::String(text) = value {
                        visit(text, proxy && name == "password")?;
                    }
                } else {
                    visit_secrets(value, name == "env" || name == "headers", name == "proxy", visit)?;
                }
            }
        }
        serde_json::Value::Array(values) => {
            for value in values {
                visit_secrets(value, credentials, proxy, visit)?;
            }
        }
        _ => {}
    }
    Ok(())
}

impl SecretFile {
    pub fn new(path: PathBuf) -> Self {
        Self::with_legacy(path, |v| serde_json::from_value(v).ok())
    }

    /// For the startup migration with a user-visible choice to retry or discard.
    pub(crate) fn ssh_passwords(path: PathBuf) -> Self {
        Self { keep_legacy_until_moved: true, ..Self::new(path) }
    }

    pub fn with_legacy(path: PathBuf, legacy: Legacy) -> Self {
        Self::with_vault(path, legacy, Arc::new(DefaultStore))
    }

    pub fn with_vault(path: PathBuf, legacy: Legacy, vault: Arc<dyn Vault>) -> Self {
        Self { path, legacy, vault, keep_legacy_until_moved: false }
    }

    pub fn get(&self, key: &str) -> Option<String> {
        off_runtime(|| {
            let _g = LOCK.lock();
            match self.load() {
                Contents::Index(mut index) if index.keys.contains(key) => {
                    match self.vault.get(&service(&index.id), key) {
                        Ok(secret) => Some(secret),
                        Err(StoreError::NoEntry) => {
                            // Removed outside the app: stop listing it.
                            index.keys.remove(key);
                            self.write_logged(&index);
                            None
                        }
                        Err(e) => {
                            tracing::warn!("saved passwords: {key}: {e}");
                            None
                        }
                    }
                }
                Contents::Index(_) => None,
                Contents::Plaintext(mut old, _) => old.remove(key),
            }
        })
    }

    pub fn set(&self, key: &str, secret: &str) -> IdeResult<()> {
        off_runtime(|| {
            let _g = LOCK.lock();
            let mut index = match self.load() {
                Contents::Index(index) => index,
                Contents::Plaintext(_, why) => return Err(unavailable(&why)),
            };
            let service = service(&index.id);
            self.vault.set(&service, key, secret).map_err(|e| unavailable(&e.to_string()))?;
            if index.keys.insert(key.to_owned())
                && let Err(e) = self.write(&index)
            {
                let _ = self.vault.delete(&service, key);
                return Err(e);
            }
            Ok(())
        })
    }

    pub fn delete(&self, key: &str) {
        if let Err(error) = self.try_delete(key) {
            tracing::warn!("{}", error.message);
        }
    }

    /// Deletes a saved value while reporting keychain/index failures to callers
    /// that expose credential management to the user.
    pub fn try_delete(&self, key: &str) -> IdeResult<()> {
        off_runtime(|| {
            let _g = LOCK.lock();
            match self.load() {
                Contents::Index(mut index) => {
                    if !index.keys.contains(key) {
                        return Ok(());
                    }
                    match self.vault.delete(&service(&index.id), key) {
                        Ok(()) | Err(StoreError::NoEntry) => {}
                        Err(_) => return Err(unavailable("cannot remove credential from ~/.thoughtworks/secrets")),
                    }
                    index.keys.remove(key);
                    self.write(&index)
                }
                Contents::Plaintext(mut old, _) => {
                    if old.remove(key).is_none() {
                        return Ok(());
                    }
                    // A partially completed migration may have copied this value.
                    if let Some(id) = self.pending_id()
                        && let Err(e) = self.vault.delete(&service(&id), key)
                        && !matches!(e, StoreError::NoEntry)
                    {
                        return Err(unavailable("cannot remove partially migrated credential"));
                    }
                    self.write(&old)
                }
            }
        })
    }

    /// Every stored key, sorted (the secrets themselves stay private).
    pub fn keys(&self) -> Vec<String> {
        off_runtime(|| {
            let _g = LOCK.lock();
            match self.load() {
                Contents::Index(index) => index.keys.into_iter().collect(),
                Contents::Plaintext(old, _) => old.into_keys().collect(),
            }
        })
    }

    fn read(&self) -> std::io::Result<Stored> {
        use std::io::{Error, ErrorKind};
        let bytes = match std::fs::read(&self.path) {
            Err(e) if e.kind() == ErrorKind::NotFound => {
                return Ok(Stored::Index(Index { id: new_id(), keys: BTreeSet::new() }));
            }
            other => other?,
        };
        let value = serde_json::from_slice::<serde_json::Value>(&bytes)
            .map_err(|_| Error::new(ErrorKind::InvalidData, "invalid JSON"))?;
        if let Ok(index) = serde_json::from_value::<Index>(value.clone()) {
            return Ok(Stored::Index(index));
        }
        (self.legacy)(value).map(Stored::Legacy).ok_or_else(|| Error::new(ErrorKind::InvalidData, "unknown format"))
    }

    fn load(&self) -> Contents {
        match self.read() {
            Ok(Stored::Index(index)) => Contents::Index(index),
            Ok(Stored::Legacy(old)) => self.migrate(old),
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => self.set_aside(&e.to_string()),
            Err(e) => Contents::Plaintext(BTreeMap::new(), format!("{}: {e}", self.path.display())),
        }
    }

    /// `Some` means plaintext remains. Never overwrite an index that another window
    /// already migrated; an unreadable file is set aside, as on any other access.
    pub(crate) fn resolve_legacy(&self, action: LegacyPasswordAction) -> IdeResult<Option<String>> {
        off_runtime(|| {
            let _g = LOCK.lock();
            let old = match self.read() {
                Ok(Stored::Legacy(old)) => old,
                Ok(Stored::Index(_)) => return Ok(None),
                Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
                    return match self.set_aside(&e.to_string()) {
                        Contents::Index(_) => Ok(None),
                        Contents::Plaintext(_, why) => Err(unavailable(&why)),
                    };
                }
                Err(e) => return Err(unavailable(&format!("{}: {e}", self.path.display()))),
            };
            if matches!(action, LegacyPasswordAction::Check) && !old.is_empty() {
                return Ok(Some("Migration is incomplete.".into()));
            }
            if matches!(action, LegacyPasswordAction::RemovePlaintext) || old.is_empty() {
                // A partial move may already have secured some keys. Preserve their
                // namespace without needing the vault to be unlocked to remove plaintext.
                let pending = self.pending_path();
                let index = match std::fs::read_to_string(&pending) {
                    Ok(id) if !id.trim().is_empty() => Index { id: id.trim().into(), keys: old.into_keys().collect() },
                    Ok(_) => return Err(unavailable("empty migration id")),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Index { id: new_id(), keys: BTreeSet::new() },
                    Err(e) => return Err(unavailable(&format!("{}: {e}", pending.display()))),
                };
                self.write(&index)?;
                if let Err(e) = std::fs::remove_file(&pending)
                    && e.kind() != std::io::ErrorKind::NotFound
                {
                    tracing::warn!("saved passwords: could not remove {}: {e}", pending.display());
                }
                return Ok(None);
            }
            Ok(match self.migrate(old) {
                Contents::Index(_) => None,
                Contents::Plaintext(_, why) => Some(why),
            })
        })
    }

    /// An unreadable file is renamed rather than overwritten (it may index
    /// credentials, or hold secrets); the store starts over.
    fn set_aside(&self, why: &str) -> Contents {
        let aside = self.path.with_extension(format!("json.unreadable-{}", new_id()));
        tracing::warn!("saved passwords: {}: {why}; moved to {}", self.path.display(), aside.display());
        if let Err(e) = std::fs::rename(&self.path, &aside) {
            // Not overwritten either: nothing is saved until it can be moved.
            return Contents::Plaintext(BTreeMap::new(), format!("{}: {e}", self.path.display()));
        }
        Contents::Index(Index { id: new_id(), keys: BTreeSet::new() })
    }

    fn pending_path(&self) -> PathBuf {
        self.path.with_extension("json.migrating")
    }

    /// The id of a move that has not finished (see [`SecretFile::migrate`]).
    fn pending_id(&self) -> Option<String> {
        let id = std::fs::read_to_string(self.pending_path()).ok()?;
        Some(id.trim().to_owned()).filter(|id| !id.is_empty())
    }

    /// Moves an older version's secrets to the credential store, key by key; a secret
    /// the store refuses for good (too long, say) is forgotten unless the caller
    /// offers explicit recovery. The old file is replaced only when everything else was moved.
    /// Until then the id waits in `<file>.migrating`, so a retry after a failure or a
    /// crash overwrites the same credentials instead of copying them again.
    fn migrate(&self, old: BTreeMap<String, String>) -> Contents {
        if !self.vault.available() {
            return Contents::Plaintext(old, "no credential store".into());
        }
        let pending = self.pending_path();
        let id = match self.pending_id() {
            Some(id) => id,
            None => {
                let id = new_id();
                if let Err(e) = std::fs::write(&pending, &id) {
                    return Contents::Plaintext(old, format!("{}: {e}", pending.display()));
                }
                id
            }
        };
        let mut index = Index { id, keys: BTreeSet::new() };
        for (key, secret) in &old {
            match self.vault.set(&service(&index.id), key, secret) {
                Ok(()) => {
                    index.keys.insert(key.clone());
                }
                Err(e @ (StoreError::TooLong(..) | StoreError::Invalid(..))) if !self.keep_legacy_until_moved => {
                    tracing::warn!("saved passwords: {key} does not fit the credential store and is forgotten: {e}");
                }
                Err(e) => {
                    tracing::warn!("saved passwords: could not move {key} to the credential store: {e}");
                    return Contents::Plaintext(old, e.to_string());
                }
            }
        }
        if let Err(e) = self.write(&index) {
            return Contents::Plaintext(old, e.message);
        }
        let _ = std::fs::remove_file(&pending);
        Contents::Index(index)
    }

    fn write_logged(&self, contents: &impl Serialize) {
        if let Err(e) = self.write(contents) {
            tracing::warn!("{}", e.message);
        }
    }

    fn write(&self, contents: &impl Serialize) -> IdeResult<()> {
        let err = |e: std::io::Error| IdeError::unavailable(format!("saved passwords: {}: {e}", self.path.display()));
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(err)?;
        }
        let tmp = self.path.with_extension(format!("json.{}.tmp", new_id()));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let bytes = serde_json::to_vec_pretty(contents).map_err(|e| IdeError::internal(e.to_string()))?;
        let result = (|| {
            let mut file = options.open(&tmp).map_err(err)?;
            std::io::Write::write_all(&mut file, &bytes).map_err(err)?;
            file.sync_all().map_err(err)?;
            std::fs::rename(&tmp, &self.path).map_err(err)?;
            // Rename is the commit point; a directory-sync error cannot undo it.
            #[cfg(unix)]
            if let Some(parent) = self.path.parent() {
                let _ = std::fs::File::open(parent).and_then(|dir| dir.sync_all());
            }
            Ok(())
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        result
    }
}

fn unavailable(why: &str) -> IdeError {
    IdeError::unavailable(format!("saved passwords: {why}"))
}

/// The passphrase macOS's `ssh` keeps for identity file `key` in the login Keychain
/// (`ssh-add --apple-use-keychain`), which `UseKeychain yes` reads.
pub(crate) fn openssh_keychain_passphrase(key: &Path) -> Option<String> {
    let store = DefaultStore;
    if !store.available() {
        return None;
    }
    store.get("OpenSSH", &key.to_string_lossy()).ok()
}

/// Helpers for tests of crates that save secrets (feature `testing`).
#[cfg(any(test, feature = "testing"))]
pub mod testing {
    use std::path::{Path, PathBuf};

    /// Makes an in-memory credential store the default, so that the test never
    /// touches the user's keychain. Call it before the first secret is saved.
    pub fn use_memory_store() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| keyring_core::set_default_store(keyring_core::sample::Store::new().expect("memory store")));
    }

    /// A vault backed by the same isolated memory credential store, suitable for
    /// wrapping with failure injection without switching a global store mid-test.
    pub fn memory_vault() -> std::sync::Arc<dyn super::Vault> {
        use_memory_store();
        std::sync::Arc::new(super::DefaultStore)
    }

    /// Every file under `dir` whose bytes contain `needle`.
    pub fn files_containing(dir: &Path, needle: &str) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let mut pending = vec![dir.to_path_buf()];
        while let Some(d) = pending.pop() {
            for entry in std::fs::read_dir(&d).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    pending.push(path);
                } else if std::fs::read(&path).is_ok_and(|b| b.windows(needle.len()).any(|w| w == needle.as_bytes())) {
                    found.push(path);
                }
            }
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{files_containing, use_memory_store};
    use super::*;
    use std::collections::HashMap;

    /// A credential store that can be absent, or fail on chosen keys.
    #[derive(Default)]
    struct FakeVault {
        absent: bool,
        entries: Mutex<HashMap<(String, String), String>>,
        failing: Mutex<HashMap<String, fn() -> StoreError>>,
    }

    impl FakeVault {
        fn fail(&self, key: &str, error: fn() -> StoreError) {
            self.failing.lock().insert(key.to_owned(), error);
        }

        fn heal(&self) {
            self.failing.lock().clear();
        }

        fn check(&self, key: &str) -> StoreResult<()> {
            if self.absent {
                return Err(StoreError::NoDefaultStore);
            }
            self.failing.lock().get(key).map_or(Ok(()), |e| Err(e()))
        }

        fn secrets(&self) -> Vec<String> {
            let mut all: Vec<_> = self.entries.lock().values().cloned().collect();
            all.sort();
            all
        }
    }

    impl Vault for FakeVault {
        fn available(&self) -> bool {
            !self.absent
        }
        fn get(&self, service: &str, key: &str) -> StoreResult<String> {
            self.check(key)?;
            self.entries.lock().get(&(service.to_owned(), key.to_owned())).cloned().ok_or(StoreError::NoEntry)
        }
        fn set(&self, service: &str, key: &str, secret: &str) -> StoreResult<()> {
            self.check(key)?;
            self.entries.lock().insert((service.to_owned(), key.to_owned()), secret.to_owned());
            Ok(())
        }
        fn delete(&self, service: &str, key: &str) -> StoreResult<()> {
            self.check(key)?;
            self.entries.lock().remove(&(service.to_owned(), key.to_owned())).map(|_| ()).ok_or(StoreError::NoEntry)
        }
    }

    fn platform() -> StoreError {
        StoreError::PlatformFailure("locked".into())
    }

    fn with_fake(path: &std::path::Path, vault: &Arc<FakeVault>) -> SecretFile {
        SecretFile::with_vault(path.to_path_buf(), |v| serde_json::from_value(v).ok(), vault.clone())
    }

    const OLD: &str = r#"{"https://a.example": "me\nold-a", "https://b.example": "me\nold-b"}"#;

    #[test]
    fn references_are_immutable_and_exported_only_as_placeholders() {
        use_memory_store();
        let store = SecretReferences::new("reference-test");
        let mut value = serde_json::json!({"agents": {"mcpServers": {"demo": {
            "env": {"API_TOKEN": "original-token", "PATH": "/bin"},
            "headers": {"Authorization": "Bearer original", "Accept": "application/json"}
        }}}});
        store.protect_json(&mut value).unwrap();
        let previous = value.clone();
        assert!(!value.to_string().contains("original"));
        assert_eq!(value["agents"]["mcpServers"]["demo"]["env"]["PATH"], "/bin");
        value["agents"]["mcpServers"]["demo"]["env"]["API_TOKEN"] = "replacement".into();
        store.protect_json(&mut value).unwrap();
        let mut rollback = previous;
        store.resolve_json(&mut rollback).unwrap();
        assert_eq!(rollback["agents"]["mcpServers"]["demo"]["env"]["API_TOKEN"], "original-token");
        SecretReferences::redact_json(&mut value);
        assert_eq!(value["agents"]["mcpServers"]["demo"]["env"]["API_TOKEN"], SECRET_PLACEHOLDER);
        assert!(store.protect_json(&mut value).is_err());
    }

    #[test]
    fn unavailable_vault_does_not_mutate_candidate_or_save_plaintext() {
        let store =
            SecretReferences::with_vault("unavailable", Arc::new(FakeVault { absent: true, ..Default::default() }));
        let mut value = serde_json::json!({"env": {"apiKey": "keep-this-secret"}});
        let original = value.clone();
        assert!(store.protect_json(&mut value).is_err());
        assert_eq!(value, original);
    }

    #[test]
    fn a_pending_plaintext_migration_can_be_retried_or_explicitly_discarded() {
        use LegacyPasswordAction::{Check, RemovePlaintext, Retry};
        for discard in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp.path().join("ssh-passwords.json");
            let vault = Arc::new(FakeVault::default());
            let file = with_fake(&path, &vault);
            assert!(file.resolve_legacy(Check).unwrap().is_none());
            assert!(!path.exists());
            std::fs::write(&path, OLD).unwrap();
            vault.fail("https://b.example", platform);
            assert!(file.resolve_legacy(Retry).unwrap().is_some());
            assert!(file.resolve_legacy(Check).unwrap().is_some());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), OLD);
            if discard {
                assert!(file.resolve_legacy(RemovePlaintext).unwrap().is_none());
            }
            vault.heal();
            assert!(file.resolve_legacy(Retry).unwrap().is_none());
            // A stale action from another window cannot erase a migrated index.
            assert!(file.resolve_legacy(RemovePlaintext).unwrap().is_none());
            assert_eq!(files_containing(tmp.path(), "old-"), Vec::<PathBuf>::new());
            assert_eq!(file.get("https://a.example").as_deref(), Some("me\nold-a"));
            assert_eq!(file.get("https://b.example").as_deref(), (!discard).then_some("me\nold-b"));
        }
    }

    #[test]
    fn removing_plaintext_needs_no_vault_and_sets_an_unknown_format_aside() {
        use LegacyPasswordAction::{RemovePlaintext, Retry};
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("ssh-passwords.json");
        let vault = Arc::new(FakeVault { absent: true, ..Default::default() });
        let file = with_fake(&path, &vault);
        std::fs::write(&path, OLD).unwrap();
        assert!(file.resolve_legacy(Retry).unwrap().is_some());
        assert!(file.resolve_legacy(RemovePlaintext).unwrap().is_none());
        assert!(files_containing(tmp.path(), "old-").is_empty());
        assert!(file.keys().is_empty());
        std::fs::write(&path, "unknown-format").unwrap();
        assert!(file.resolve_legacy(RemovePlaintext).unwrap().is_none());
        let aside = files_containing(tmp.path(), "unknown-format");
        assert_eq!(aside.len(), 1);
        assert_ne!(aside[0], path);
    }

    #[test]
    fn ssh_keeps_the_only_copy_until_the_user_can_choose_what_to_do() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("ssh-passwords.json");
        let vault = Arc::new(FakeVault::default());
        let file = SecretFile { vault: vault.clone(), ..SecretFile::ssh_passwords(path.clone()) };
        vault.fail("box", || StoreError::TooLong("password".into(), 2560));
        std::fs::write(&path, r#"{"box":"legacy-value"}"#).unwrap();
        assert!(file.resolve_legacy(LegacyPasswordAction::Retry).unwrap().is_some());
        assert_eq!(file.get("box").as_deref(), Some("legacy-value"));
        assert_eq!(files_containing(tmp.path(), "legacy-value"), std::slice::from_ref(&path));
    }

    #[test]
    fn a_malformed_ssh_file_is_set_aside_instead_of_blocking_new_saves() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("ssh-passwords.json");
        let vault = Arc::new(FakeVault::default());
        let file = SecretFile { vault: vault.clone(), ..SecretFile::ssh_passwords(path.clone()) };
        std::fs::write(&path, "{ malformed").unwrap();
        assert!(file.resolve_legacy(LegacyPasswordAction::Check).unwrap().is_none());
        let aside = files_containing(tmp.path(), "{ malformed");
        assert_eq!(aside.len(), 1);
        assert_ne!(aside[0], path);
        file.set("box", "new-value").unwrap();
        assert_eq!(file.get("box").as_deref(), Some("new-value"));
        assert!(files_containing(tmp.path(), "new-value").is_empty());
    }

    #[test]
    fn saved_secrets_never_reach_disk() {
        use_memory_store();
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("ssh-passwords.json");
        SecretFile::new(path.clone()).set("a", "hunter2-ssh").unwrap();
        assert_eq!(files_containing(tmp.path(), "hunter2-ssh"), Vec::<PathBuf>::new());
        let reopened = SecretFile::new(path);
        assert_eq!(reopened.get("a").as_deref(), Some("hunter2-ssh"));
        assert_eq!(reopened.keys(), ["a"]);
    }

    #[test]
    fn moves_plaintext_files_of_older_versions_off_disk() {
        use_memory_store();
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("git-credentials.json");
        std::fs::write(&path, r#"{"https://example.com": "me\nold-pw"}"#).unwrap();
        let file = SecretFile::new(path.clone());
        assert_eq!(file.keys(), ["https://example.com"]);
        assert_eq!(files_containing(tmp.path(), "old-pw"), Vec::<PathBuf>::new());
        assert_eq!(SecretFile::new(path).get("https://example.com").as_deref(), Some("me\nold-pw"));
    }

    #[test]
    fn a_failed_move_keeps_the_old_file_and_the_retry_converges() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("git-credentials.json");
        std::fs::write(&path, OLD).unwrap();
        let vault = Arc::new(FakeVault::default());
        vault.fail("https://b.example", platform);

        let file = with_fake(&path, &vault);
        assert_eq!(file.get("https://a.example").as_deref(), Some("me\nold-a"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), OLD, "the old file is untouched");
        assert!(file.set("https://c.example", "me\nnew").unwrap_err().message.contains("locked"));

        vault.heal();
        assert_eq!(file.keys(), ["https://a.example", "https://b.example"]);
        assert_eq!(files_containing(tmp.path(), "old-a"), Vec::<PathBuf>::new());
        assert_eq!(vault.secrets(), ["me\nold-a", "me\nold-b"], "the retry overwrote, not copied");
        assert!(!path.with_extension("json.migrating").exists());
        assert_eq!(with_fake(&path, &vault).get("https://b.example").as_deref(), Some("me\nold-b"));
    }

    #[test]
    fn forgetting_during_a_pending_move_forgets_the_copy_too() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("git-credentials.json");
        std::fs::write(&path, OLD).unwrap();
        let vault = Arc::new(FakeVault::default());
        vault.fail("https://b.example", platform);

        let file = with_fake(&path, &vault);
        file.delete("https://a.example");
        vault.heal();
        assert_eq!(file.keys(), ["https://b.example"]);
        assert_eq!(vault.secrets(), ["me\nold-b"]);
    }

    #[test]
    fn a_permanently_rejected_secret_keeps_legacy_file_and_blocks_new_writes() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("git-credentials.json");
        std::fs::write(&path, OLD).unwrap();
        let vault = Arc::new(FakeVault::default());
        vault.fail("https://b.example", || StoreError::TooLong("password".into(), 2560));

        let file = with_fake(&path, &vault);
        assert_eq!(file.keys(), ["https://a.example", "https://b.example"]);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), OLD);
        assert!(file.set("https://c.example", "me\nnew").is_err());
        vault.heal();
        assert_eq!(file.get("https://b.example").as_deref(), Some("me\nold-b"));
        assert!(files_containing(tmp.path(), "old-b").is_empty());
    }

    #[test]
    fn without_a_credential_store_the_old_file_is_read_and_nothing_new_is_saved() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("git-credentials.json");
        std::fs::write(&path, OLD).unwrap();
        let vault = Arc::new(FakeVault { absent: true, ..Default::default() });

        let file = with_fake(&path, &vault);
        assert_eq!(file.get("https://a.example").as_deref(), Some("me\nold-a"));
        assert!(file.set("https://c.example", "me\nnew").unwrap_err().message.contains("no credential store"));
        assert_eq!(files_containing(tmp.path(), "me\nnew"), Vec::<PathBuf>::new());
        assert!(!path.with_extension("json.migrating").exists());

        file.delete("https://a.example");
        assert_eq!(file.keys(), ["https://b.example"]);
        assert_eq!(files_containing(tmp.path(), "old-a"), Vec::<PathBuf>::new());
    }

    #[test]
    fn forgets_only_what_the_store_forgot() {
        let tmp = tempfile::tempdir().unwrap();
        let vault = Arc::new(FakeVault::default());
        let file = with_fake(&tmp.path().join("ssh-passwords.json"), &vault);
        file.set("a", "pw").unwrap();
        vault.fail("a", platform);
        file.delete("a");
        assert_eq!(file.keys(), ["a"], "still listed, so that forgetting can be retried");
        vault.heal();
        file.delete("a");
        assert_eq!(file.keys(), Vec::<String>::new());
        assert_eq!(vault.secrets(), Vec::<String>::new());
    }

    #[test]
    fn a_secret_removed_outside_the_app_is_no_longer_listed() {
        let tmp = tempfile::tempdir().unwrap();
        let vault = Arc::new(FakeVault::default());
        let file = with_fake(&tmp.path().join("ssh-passwords.json"), &vault);
        file.set("a", "pw").unwrap();
        vault.entries.lock().clear();
        assert_eq!(file.get("a"), None);
        assert_eq!(file.keys(), Vec::<String>::new());
    }

    #[test]
    fn a_failed_index_write_takes_the_secret_back_out_of_the_store() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("ssh-passwords.json");
        std::fs::create_dir(&path).unwrap();
        let vault = Arc::new(FakeVault::default());
        assert!(with_fake(&path, &vault).set("a", "pw").is_err());
        assert_eq!(vault.secrets(), Vec::<String>::new());
    }

    #[test]
    fn an_unreadable_file_is_set_aside_not_overwritten() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("ssh-passwords.json");
        std::fs::write(&path, "{ not json").unwrap();
        let vault = Arc::new(FakeVault::default());
        let file = with_fake(&path, &vault);
        assert_eq!(file.keys(), Vec::<String>::new());
        file.set("a", "pw").unwrap();
        std::fs::write(&path, "{ not json either").unwrap();
        assert_eq!(file.keys(), Vec::<String>::new());
        assert_eq!(files_containing(tmp.path(), "{ not json").len(), 2, "both kept, neither overwritten");
    }

    #[test]
    fn stores_and_forgets_secrets() {
        use_memory_store();
        let tmp = tempfile::tempdir().unwrap();
        let file = SecretFile::new(tmp.path().join("ssh-passwords.json"));
        file.set("a", "pw").unwrap();
        assert_eq!(file.get("a").as_deref(), Some("pw"));
        file.delete("a");
        assert_eq!(file.get("a"), None);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(tmp.path().join("ssh-passwords.json")).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    /// A credential store that behaves like the Linux Secret Service client:
    /// its blocking API runs a tokio runtime.
    #[derive(Default)]
    struct NestedRuntimeVault {
        entries: Mutex<HashMap<(String, String), String>>,
    }

    fn nested_runtime() {
        tokio::runtime::Builder::new_multi_thread().build().expect("a nested runtime").block_on(async {});
    }

    impl Vault for NestedRuntimeVault {
        fn available(&self) -> bool {
            true
        }
        fn get(&self, service: &str, key: &str) -> StoreResult<String> {
            nested_runtime();
            self.entries.lock().get(&(service.to_owned(), key.to_owned())).cloned().ok_or(StoreError::NoEntry)
        }
        fn set(&self, service: &str, key: &str, secret: &str) -> StoreResult<()> {
            nested_runtime();
            self.entries.lock().insert((service.to_owned(), key.to_owned()), secret.to_owned());
            Ok(())
        }
        fn delete(&self, service: &str, key: &str) -> StoreResult<()> {
            nested_runtime();
            self.entries.lock().remove(&(service.to_owned(), key.to_owned())).map(|_| ()).ok_or(StoreError::NoEntry)
        }
    }

    /// Saving a password from a Tauri command runs on a tokio runtime; the
    /// Secret Service's blocking client starts a runtime of its own and panics
    /// when both share a thread ("Cannot start a runtime from within a runtime").
    #[tokio::test(flavor = "multi_thread")]
    async fn credential_store_access_leaves_the_async_runtime_first() {
        let tmp = tempfile::tempdir().unwrap();
        let vault = Arc::new(NestedRuntimeVault::default());
        let file =
            SecretFile::with_vault(tmp.path().join("db-passwords.json"), |v| serde_json::from_value(v).ok(), vault);
        file.set("s1", "hunter2").unwrap();
        assert_eq!(file.get("s1").as_deref(), Some("hunter2"));
        assert_eq!(file.keys(), ["s1"]);
        file.delete("s1");
        assert_eq!(file.get("s1"), None);
    }

    #[derive(Default)]
    struct CountingKeychain {
        entries: Mutex<HashMap<(String, String), String>>,
        get_calls: Mutex<usize>,
        set_calls: Mutex<usize>,
        deny_master: Mutex<bool>,
    }

    impl Vault for CountingKeychain {
        fn available(&self) -> bool {
            true
        }
        fn get(&self, service: &str, key: &str) -> StoreResult<String> {
            *self.get_calls.lock() += 1;
            if *self.deny_master.lock() && service == SERVICE && key == MASTER_KEY_ACCOUNT {
                return Err(StoreError::PlatformFailure("user denied keychain access".into()));
            }
            self.entries.lock().get(&(service.to_owned(), key.to_owned())).cloned().ok_or(StoreError::NoEntry)
        }
        fn set(&self, service: &str, key: &str, secret: &str) -> StoreResult<()> {
            *self.set_calls.lock() += 1;
            self.entries.lock().insert((service.to_owned(), key.to_owned()), secret.to_owned());
            Ok(())
        }
        fn delete(&self, service: &str, key: &str) -> StoreResult<()> {
            self.entries.lock().remove(&(service.to_owned(), key.to_owned())).map(|_| ()).ok_or(StoreError::NoEntry)
        }
    }

    #[test]
    fn envelope_vault_uses_single_keychain_master_key_for_all_secrets() {
        let tmp = tempfile::tempdir().unwrap();
        let vault_path = tmp.path().join(VAULT_FILE_NAME);
        let os = Arc::new(CountingKeychain::default());
        let env_vault = Arc::new(EnvelopeVault::with_path_and_backend(vault_path.clone(), os.clone()));

        let agent_file = SecretFile::with_vault(
            tmp.path().join("agent-secrets.json"),
            |v| serde_json::from_value(v).ok(),
            env_vault.clone(),
        );
        let proxy_file = SecretFile::with_vault(
            tmp.path().join("proxy-password.json"),
            |v| serde_json::from_value(v).ok(),
            env_vault.clone(),
        );
        let refs = SecretReferences::with_vault("mcp", env_vault.clone());

        for i in 0..8 {
            agent_file.set(&format!("agent:claude:KEY_{i}"), &format!("secret-val-{i}")).unwrap();
        }
        proxy_file.set("httpProxy.password", "proxy-super-secret").unwrap();
        let r = refs.store("mcp-bearer-token").unwrap();

        // Only ONE item (`master-key-v1`) is ever stored in the OS Keychain.
        assert_eq!(os.entries.lock().len(), 1);
        assert!(os.entries.lock().contains_key(&(SERVICE.to_owned(), MASTER_KEY_ACCOUNT.to_owned())));
        assert_eq!(*os.set_calls.lock(), 1);

        // No plaintext secrets appear anywhere on disk.
        assert!(files_containing(tmp.path(), "secret-val-0").is_empty());
        assert!(files_containing(tmp.path(), "proxy-super-secret").is_empty());
        assert!(files_containing(tmp.path(), "mcp-bearer-token").is_empty());

        // Simulate app restart / reinstall (fresh EnvelopeVault with empty master_key cache).
        *os.get_calls.lock() = 0;
        *os.set_calls.lock() = 0;
        let restarted = Arc::new(EnvelopeVault::with_path_and_backend(vault_path, os.clone()));
        let agent_reopened = SecretFile::with_vault(
            tmp.path().join("agent-secrets.json"),
            |v| serde_json::from_value(v).ok(),
            restarted.clone(),
        );
        let proxy_reopened = SecretFile::with_vault(
            tmp.path().join("proxy-password.json"),
            |v| serde_json::from_value(v).ok(),
            restarted.clone(),
        );
        let refs_reopened = SecretReferences::with_vault("mcp", restarted.clone());

        for i in 0..8 {
            assert_eq!(
                agent_reopened.get(&format!("agent:claude:KEY_{i}")).as_deref(),
                Some(format!("secret-val-{i}").as_str())
            );
        }
        assert_eq!(proxy_reopened.get("httpProxy.password").as_deref(), Some("proxy-super-secret"));
        assert_eq!(refs_reopened.resolve(&r).unwrap(), "mcp-bearer-token");

        // All 10 secrets across 3 stores unlocked with EXACTLY 1 OS Keychain read and 0 writes.
        assert_eq!(*os.get_calls.lock(), 1);
        assert_eq!(*os.set_calls.lock(), 0);
    }

    #[test]
    fn envelope_vault_migrates_legacy_keychain_items_once_and_deletes_them() {
        let tmp = tempfile::tempdir().unwrap();
        let vault_path = tmp.path().join(VAULT_FILE_NAME);
        let os = Arc::new(CountingKeychain::default());
        os.entries
            .lock()
            .insert(("ai.dishui.thoughtworks/old-ns".into(), "api-key".into()), "legacy-secret-1".into());
        os.entries
            .lock()
            .insert(("ai.dishui.thoughtworks.plugin.demo".into(), "token".into()), "legacy-secret-2".into());

        let env_vault = EnvelopeVault::with_path_and_backend(vault_path.clone(), os.clone());
        assert_eq!(env_vault.get("ai.dishui.thoughtworks/old-ns", "api-key").unwrap(), "legacy-secret-1");
        assert_eq!(env_vault.get("ai.dishui.thoughtworks.plugin.demo", "token").unwrap(), "legacy-secret-2");

        // Legacy items were deleted from OS Keychain; only `master-key-v1` remains.
        assert_eq!(os.entries.lock().len(), 1);
        assert!(os.entries.lock().contains_key(&(SERVICE.to_owned(), MASTER_KEY_ACCOUNT.to_owned())));

        // Next restart reads both from vault.enc.json with ONLY 1 OS Keychain call.
        *os.get_calls.lock() = 0;
        let restarted = EnvelopeVault::with_path_and_backend(vault_path, os.clone());
        assert_eq!(restarted.get("ai.dishui.thoughtworks/old-ns", "api-key").unwrap(), "legacy-secret-1");
        assert_eq!(restarted.get("ai.dishui.thoughtworks.plugin.demo", "token").unwrap(), "legacy-secret-2");
        assert_eq!(*os.get_calls.lock(), 1);
    }

    #[test]
    fn envelope_vault_never_overwrites_master_key_on_user_denial() {
        let tmp = tempfile::tempdir().unwrap();
        let vault_path = tmp.path().join(VAULT_FILE_NAME);
        let os = Arc::new(CountingKeychain::default());
        let env_vault = EnvelopeVault::with_path_and_backend(vault_path.clone(), os.clone());
        env_vault.set("svc", "k1", "v1").unwrap();
        let original_master = os.entries.lock().get(&(SERVICE.to_owned(), MASTER_KEY_ACCOUNT.to_owned())).cloned().unwrap();

        // Simulate restart where user clicks Deny on Keychain prompt.
        *os.deny_master.lock() = true;
        let restarted = EnvelopeVault::with_path_and_backend(vault_path, os.clone());
        assert!(restarted.get("svc", "k1").is_err());
        assert!(restarted.set("svc", "k2", "v2").is_err());
        // Master key in Keychain MUST remain untouched.
        assert_eq!(
            os.entries.lock().get(&(SERVICE.to_owned(), MASTER_KEY_ACCOUNT.to_owned())).cloned().unwrap(),
            original_master
        );

        // Once user allows access, original secret decrypts cleanly.
        *os.deny_master.lock() = false;
        assert_eq!(restarted.get("svc", "k1").unwrap(), "v1");
    }

    #[test]
    fn local_dir_envelope_vault_persists_encrypted_secrets_and_key_with_private_permissions() {
        let tmp = tempfile::tempdir().unwrap();
        let vault_dir = tmp.path().join(".thoughtworks").join("secrets");
        let vault = Arc::new(EnvelopeVault::with_local_dir(vault_dir.clone()));

        let agent_file = SecretFile::with_vault(
            tmp.path().join("agent-secrets.json"),
            |v| serde_json::from_value(v).ok(),
            vault.clone(),
        );
        let refs = SecretReferences::with_vault("mcp", vault.clone());

        agent_file.set("agent:claude:API_KEY", "sk-super-secret-value").unwrap();
        let r = refs.store("mcp-token-value").unwrap();
        assert!(r.as_str().starts_with("vault:mcp/"));
        assert!(SecretRef::parse(&format!("keychain:mcp/{}", new_id())).is_some());

        // Plaintext values must never appear anywhere on disk.
        assert!(files_containing(tmp.path(), "sk-super-secret-value").is_empty());
        assert!(files_containing(tmp.path(), "mcp-token-value").is_empty());

        let key_path = vault_dir.join(MASTER_KEY_FILE_NAME);
        let enc_path = vault_dir.join(VAULT_FILE_NAME);
        assert!(key_path.exists());
        assert!(enc_path.exists());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&vault_dir).unwrap().permissions().mode() & 0o777, 0o700);
            assert_eq!(std::fs::metadata(&key_path).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(std::fs::metadata(&enc_path).unwrap().permissions().mode() & 0o777, 0o600);
        }

        // Reopen with a fresh EnvelopeVault instance (simulating app restart) — reads cleanly without Keychain.
        let reopened = Arc::new(EnvelopeVault::with_local_dir(vault_dir));
        let agent_reopened = SecretFile::with_vault(
            tmp.path().join("agent-secrets.json"),
            |v| serde_json::from_value(v).ok(),
            reopened.clone(),
        );
        let refs_reopened = SecretReferences::with_vault("mcp", reopened);

        assert_eq!(agent_reopened.get("agent:claude:API_KEY").as_deref(), Some("sk-super-secret-value"));
        assert_eq!(refs_reopened.resolve(&r).unwrap(), "mcp-token-value");
    }

    #[test]
    fn default_user_vault_dir_targets_hidden_thoughtworks_secrets_folder() {
        if std::env::var_os(VAULT_DIR_ENV).is_none() && dirs::home_dir().is_some() {
            let dir = default_user_vault_dir();
            assert!(dir.ends_with(std::path::Path::new(".thoughtworks").join("secrets")), "{dir:?}");
        }
    }
}
