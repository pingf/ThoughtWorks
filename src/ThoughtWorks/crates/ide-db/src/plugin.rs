//! Ownership checks and surgical updates of plugin-created project sources.
use crate::{DataSource, DbManager, source};
use ide_core::{IdeError, IdeResult};
use std::path::Path;

// All DbManagers of the same root share this list. Never hold this across an await.
pub(crate) static EDIT: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

/// Host-owned connection id, unambiguous and safe for console paths.
pub fn source_id(plugin: &str, id: &str) -> String {
    format!("plugin-{}", blake3::hash(format!("{plugin}\0{id}").as_bytes()).to_hex())
}

fn owned(source: &DataSource, plugin: &str, id: &str) -> bool {
    source.id == source_id(plugin, id)
        && source.plugin_owner.as_deref() == Some(plugin)
        && source.plugin_source_id.as_deref() == Some(id)
        && !source.global
}

/// Removes the sources matching `remove` and appends `add`, keeping every other entry as stored.
fn update(root: &Path, remove: impl Fn(&DataSource) -> bool, add: Option<&DataSource>) -> IdeResult<Vec<DataSource>> {
    let old = source::load(root)?;
    let (removed, mut kept): (Vec<_>, Vec<_>) = old.into_iter().partition(|s| remove(s));
    if removed.is_empty() && add.is_none() {
        return Ok(removed);
    }
    kept.extend(add.cloned());
    source::save(root, &kept)?;
    Ok(removed)
}

/// Removes only this plugin's sources, including when their project is closed at uninstall.
pub fn remove_all(root: &Path, plugin: &str) -> IdeResult<Vec<DataSource>> {
    let _guard = EDIT.lock();
    update(root, |s| s.plugin_owner.as_deref() == Some(plugin), None)
}

impl DbManager {
    /// Lists private source ids without exposing any connection settings.
    pub fn plugin_sources(&self, plugin: &str) -> IdeResult<Vec<String>> {
        Ok(source::load(&self.root)?
            .into_iter()
            .filter(|s| s.plugin_owner.as_deref() == Some(plugin))
            .filter_map(|s| s.plugin_source_id)
            .collect())
    }
    /// Checks the stored owner, even if a user-created source uses the host's id format.
    pub fn plugin_source(&self, plugin: &str, id: &str) -> IdeResult<DataSource> {
        source::load(&self.root)?
            .into_iter()
            .find(|s| owned(s, plugin, id))
            .ok_or_else(|| IdeError::not_found("no owned data source with this id"))
    }
    /// Replaces only an owned source and disconnects its old pools.
    pub async fn upsert_plugin_source(&self, plugin: &str, id: &str, mut source: DataSource) -> IdeResult<()> {
        source.id = source_id(plugin, id);
        source.plugin_owner = Some(plugin.into());
        source.plugin_source_id = Some(id.into());
        source.global = false;
        {
            let _guard = EDIT.lock();
            let all = self.sources()?;
            if all.iter().any(|s| s.id == source.id && !owned(s, plugin, id)) {
                return Err(IdeError::not_found("no owned data source with this id"));
            }
            if !all.iter().any(|s| owned(s, plugin, id)) && self.plugin_sources(plugin)?.len() >= 64 {
                return Err(IdeError::invalid("at most 64 sources per plugin and project"));
            }
            update(&self.root, |s| owned(s, plugin, id), Some(&source))?;
        }
        self.disconnect_source(&source.id).await;
        Ok(())
    }
    /// Deletes an owned source and all its saved/session credentials.
    pub async fn remove_plugin_source(&self, plugin: &str, id: &str) -> IdeResult<()> {
        let source = {
            let _guard = EDIT.lock();
            let source = self.plugin_source(plugin, id)?;
            update(&self.root, |s| owned(s, plugin, id), None)?;
            source
        };
        self.forget_plugin_source(&source.id).await;
        Ok(())
    }
    /// Completes cleanup after removal from the list.
    pub async fn forget_plugin_source(&self, id: &str) {
        for key in [id.to_owned(), crate::secrets::ssh_key(id), format!("{id}#sso")] {
            self.session_passwords.lock().remove(&key);
            self.saved_passwords.delete(&key);
        }
        self.disconnect_source(id).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DbDriver, secrets::SecretStore};
    #[tokio::test]
    async fn ownership_preserves_unrelated_sources_and_cleans_credentials() {
        ide_ssh::secrets::testing::use_memory_store();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("project");
        std::fs::create_dir_all(root.join(".thoughtworks")).unwrap();
        let original =
            "[[data-source]]\nid = 'user'\nname='Mine'\ndriver='postgres'\n\n[data-source.options]\ntimeZone = 'UTC'\n";
        std::fs::write(root.join(".thoughtworks/data-sources.toml"), original).unwrap();
        let user = source::load(&root).unwrap();
        assert_eq!(user[0].options.time_zone, "UTC");
        let secrets = tmp.path().join("passwords.json");
        let db = DbManager::new(
            root.clone(),
            secrets.clone(),
            tmp.path().join("history.json"),
            std::sync::Arc::new(ide_ssh::SshManager::new(tmp.path().join("ssh.json"))),
        );
        let settings =
            DataSource { name: "Plugin".into(), driver: DbDriver::Postgres, save_password: true, ..Default::default() };
        db.upsert_plugin_source("a", "local", settings.clone()).await.unwrap();
        assert_eq!(source::load(&root).unwrap()[0], user[0]);
        db.upsert_plugin_source("b", "local", settings.clone()).await.unwrap();
        assert_eq!(db.plugin_sources("a").unwrap(), ["local"]);
        assert!(db.plugin_source("a", "user").is_err());
        assert!(db.remove_plugin_source("a", "user").await.is_err());
        let source = db.plugin_source("a", "local").unwrap();
        db.set_password(&source.id, Some("top-secret".into()), true).await.unwrap();
        let store = SecretStore::new(secrets, &root);
        assert_eq!(store.get(&source.id).as_deref(), Some("top-secret"));
        db.upsert_plugin_source("a", "local", DataSource { name: "Updated".into(), ..settings }).await.unwrap();
        assert_eq!(store.get(&source.id).as_deref(), Some("top-secret"));
        db.remove_plugin_source("a", "local").await.unwrap();
        assert!(store.get(&source.id).is_none());
        assert_eq!(db.plugin_sources("b").unwrap(), ["local"]);
        remove_all(&root, "b").unwrap();
        assert_eq!(source::load(&root).unwrap(), user);
    }
    #[tokio::test]
    async fn project_owned_credentials_do_not_replace_a_shadowed_global_sources_password() {
        ide_ssh::secrets::testing::use_memory_store();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("project");
        let global = tmp.path().join("global");
        let global_store = ide_store::memory_app();
        let passwords = tmp.path().join("passwords.json");
        let db = DbManager::new(
            root.clone(),
            passwords.clone(),
            tmp.path().join("history.json"),
            std::sync::Arc::new(ide_ssh::SshManager::new(tmp.path().join("ssh.json"))),
        )
        .with_global_sources(global.clone(), global_store.clone());
        db.upsert_plugin_source(
            "plugin",
            "local",
            DataSource { name: "Owned".into(), save_password: true, ..Default::default() },
        )
        .await
        .unwrap();
        let owned = db.plugin_source("plugin", "local").unwrap();
        source::save_global(
            &global_store,
            &global,
            &[DataSource { id: owned.id.clone(), name: "Global user source".into(), ..Default::default() }],
        )
        .unwrap();
        let global_store = SecretStore::new(passwords.clone(), &global);
        global_store.set(&owned.id, "user-secret").unwrap();
        db.set_password(&owned.id, Some("plugin-secret".into()), true).await.unwrap();
        assert_eq!(SecretStore::new(passwords, &root).get(&owned.id).as_deref(), Some("plugin-secret"));
        assert_eq!(global_store.get(&owned.id).as_deref(), Some("user-secret"));
        db.remove_plugin_source("plugin", "local").await.unwrap();
        assert_eq!(global_store.get(&owned.id).as_deref(), Some("user-secret"));
    }
    #[tokio::test]
    async fn a_user_source_cannot_be_claimed_by_predicting_its_id() {
        let tmp = tempfile::tempdir().unwrap();
        let db = DbManager::new(
            tmp.path().join("project"),
            tmp.path().join("passwords.json"),
            tmp.path().join("history.json"),
            std::sync::Arc::new(ide_ssh::SshManager::new(tmp.path().join("ssh.json"))),
        );
        let source = DataSource { id: source_id("plugin", "x"), name: "User".into(), ..Default::default() };
        db.save_sources(vec![source.clone()]).await.unwrap();
        assert!(db.upsert_plugin_source("plugin", "x", source.clone()).await.is_err());
        assert_eq!(db.sources().unwrap(), [source]);
    }
}
