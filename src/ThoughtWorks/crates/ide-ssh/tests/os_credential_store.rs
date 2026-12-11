//! Saved passwords against the real local encrypted vault (`.thoughtworks/secrets/vault.enc.json`
//! unlocked by `.thoughtworks/secrets/vault.key`, without touching OS Keychain).

use ide_ssh::secrets::{SecretFile, set_vault_dir};

/// Forgets every key of the file, also when the test panics.
struct Forget<'a>(&'a SecretFile);

impl Drop for Forget<'_> {
    fn drop(&mut self) {
        for key in self.0.keys() {
            self.0.delete(&key);
        }
    }
}

#[test]
fn saves_moves_and_forgets_in_the_local_encrypted_vault() {
    let tmp = tempfile::tempdir().unwrap();
    let vault_dir = tmp.path().join(".thoughtworks").join("secrets");
    set_vault_dir(vault_dir.clone());
    let path = tmp.path().join("git-credentials.json");
    std::fs::write(&path, r#"{"https://old.example": "me\nold-os-pw"}"#).unwrap();
    let file = SecretFile::new(path.clone());
    let forget = Forget(&file);
    file.set("https://new.example", "me\nnew-os-pw").unwrap();
    let on_disk = std::fs::read_to_string(&path).unwrap();
    assert!(!on_disk.contains("old-os-pw") && !on_disk.contains("new-os-pw"), "{on_disk}");
    assert!(vault_dir.join("vault.key").exists());
    assert!(vault_dir.join("vault.enc.json").exists());

    let reopened = SecretFile::new(path);
    assert_eq!(reopened.get("https://old.example").as_deref(), Some("me\nold-os-pw"));
    assert_eq!(reopened.get("https://new.example").as_deref(), Some("me\nnew-os-pw"));
    drop(forget);
    assert_eq!(reopened.keys(), Vec::<String>::new());
    assert_eq!(reopened.get("https://old.example"), None);
}
