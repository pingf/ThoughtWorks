//! Plugin secret storage backed by ThoughtWorks' local encrypted vault
//! (`~/.thoughtworks/secrets/vault.enc.json`, no OS Keychain).

use std::path::PathBuf;

/// Where plugin secrets live (ThoughtWorks' local encrypted vault in `.thoughtworks/secrets`).
/// Plugins can only ask whether one is set; values go out only inside `net` requests.
pub trait SecretStore: Send + Sync {
    fn get(&self, plugin: &str, name: &str) -> Option<String>;
    /// Sets, or (`None`) deletes.
    fn set(&self, plugin: &str, name: &str, value: Option<&str>) -> Result<(), String>;
}

/// Plugin secret store backed by ThoughtWorks' local encrypted vault (`~/.thoughtworks/secrets`)
/// with a reference-only index per plugin. Existing plaintext `secrets.json` files migrate on
/// first access; failures preserve them.
pub struct KeychainSecretStore {
    pub dir: PathBuf,
}

impl KeychainSecretStore {
    pub(super) fn file(&self, plugin: &str) -> PathBuf {
        self.dir.join(plugin).join("secrets.json")
    }

    fn store(&self, plugin: &str) -> ide_ssh::secrets::SecretFile {
        ide_ssh::secrets::SecretFile::new(self.file(plugin))
    }
}

impl SecretStore for KeychainSecretStore {
    fn get(&self, plugin: &str, name: &str) -> Option<String> {
        self.store(plugin).get(name)
    }

    fn set(&self, plugin: &str, name: &str, value: Option<&str>) -> Result<(), String> {
        std::fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
        ide_vfs::create_private_dir(&self.dir.join(plugin)).map_err(|e| e.to_string())?;
        let store = self.store(plugin);
        match value {
            Some(value) => store.set(name, value).map_err(|e| e.message),
            None => store.try_delete(name).map_err(|e| e.message),
        }
    }
}
