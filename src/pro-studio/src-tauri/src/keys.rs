//! Dual Key Vault:
//! 1. License Signing Key (`~/.thoughtworks/pro/license-signing.key`, Ed25519 PKCS#8 PEM)
//!    -> signs offline `.twlic` licenses; public key is 43-char base64url in `license.pub`.
//! 2. Publisher Package Signing Key (`~/.thoughtworks/pro/package-signing.key`, 32-byte raw seed base64)
//!    -> signs `.thoughtplugin` archives; public key is 44-char standard base64 in marketplace index.

use crate::license::{decode_pkcs8_pem, encode_pkcs8_pem, parse_public_key_base64url, public_key_base64url};
use crate::workspace::ProPluginInfo;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::SigningKey;
use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyStatusInfo {
    pub path: String,
    pub exists: bool,
    pub valid: bool,
    pub public_key: Option<String>,
    pub key_format: String,
    pub permissions_ok: bool,
    pub permissions_note: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginKeySyncInfo {
    pub slug: String,
    pub id: String,
    pub name: String,
    pub license_pub_path: String,
    pub plugin_public_key: Option<String>,
    pub status: String, // "matched" | "mismatched" | "missing_plugin_pub" | "missing_signing_key"
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VaultStatus {
    pub license_key: KeyStatusInfo,
    pub publisher_key: KeyStatusInfo,
    pub plugin_sync: Vec<PluginKeySyncInfo>,
}

pub fn default_license_key_path() -> Result<PathBuf, String> {
    let home = dirs::home_dir().ok_or_else(|| "Cannot determine user home directory".to_string())?;
    Ok(home.join(".thoughtworks/pro/license-signing.key"))
}

pub fn default_publisher_key_path() -> Result<PathBuf, String> {
    if let Ok(override_path) = std::env::var("TW_PLUGIN_PUBLISHER_KEY") {
        let trimmed = override_path.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
        }
    }
    let home = dirs::home_dir().ok_or_else(|| "Cannot determine user home directory".to_string())?;
    Ok(home.join(".thoughtworks/pro/package-signing.key"))
}

fn ensure_outside_workspace(key_path: &Path, workspace_root: Option<&Path>) -> Result<(), String> {
    let Some(root) = workspace_root else {
        return Ok(());
    };
    let abs_root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    // Also check parent repo root if workspace_root is `.../src/ThoughtWorks`
    let repo_root = abs_root
        .parent()
        .and_then(|p| p.parent())
        .filter(|p| p.join(".git").exists())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| abs_root.clone());

    let candidate = if key_path.exists() {
        fs::canonicalize(key_path).unwrap_or_else(|_| key_path.to_path_buf())
    } else if let Some(parent) = key_path.parent() {
        let resolved_parent = fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
        resolved_parent.join(key_path.file_name().unwrap_or_default())
    } else {
        key_path.to_path_buf()
    };

    if candidate.starts_with(&abs_root) || candidate.starts_with(&repo_root) {
        return Err(
            "Security guard: private signing keys must be stored outside the repository checkout (for example ~/.thoughtworks/pro/).".into(),
        );
    }
    Ok(())
}

#[cfg(unix)]
fn check_file_permissions(path: &Path) -> (bool, Option<String>) {
    use std::os::unix::fs::PermissionsExt;
    match fs::metadata(path) {
        Ok(meta) => {
            let mode = meta.permissions().mode() & 0o777;
            if mode & 0o077 == 0 {
                (true, Some(format!("{mode:04o}")))
            } else {
                (false, Some(format!("{mode:04o} (recommend 0600)")))
            }
        }
        Err(_) => (true, None),
    }
}

#[cfg(not(unix))]
fn check_file_permissions(_path: &Path) -> (bool, Option<String>) {
    (true, None)
}

fn write_secret_file(path: &Path, content: &str, overwrite: bool) -> Result<(), String> {
    if path.exists() && !overwrite {
        return Err(format!(
            "Key file already exists at {}. Confirm overwrite to rotate it.",
            path.display()
        ));
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Failed to create key directory: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
    }
    fs::write(path, content).map_err(|e| format!("Failed to write key file {}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("Failed to set 0600 permissions on {}: {e}", path.display()))?;
    }
    Ok(())
}

pub fn decode_publisher_key(text: &str) -> Result<SigningKey, String> {
    let encoded = text.trim();
    if encoded.contains("BEGIN PRIVATE KEY") {
        return Err(
            "This file is a PKCS#8 PEM license key, not a publisher package signing key (expected 32-byte raw base64 seed).".into(),
        );
    }
    let seed = STANDARD
        .decode(encoded.as_bytes())
        .map_err(|_| "Invalid base64 in publisher package key".to_string())?;
    let arr: [u8; 32] = seed
        .try_into()
        .map_err(|_| "Publisher package key must decode to exactly 32 bytes".to_string())?;
    if STANDARD.encode(arr) != encoded {
        return Err("Publisher package key must be canonical standard base64".into());
    }
    Ok(SigningKey::from_bytes(&arr))
}

pub fn encode_publisher_key(seed: &[u8; 32]) -> String {
    format!("{}\n", STANDARD.encode(seed))
}

pub fn publisher_public_key_base64(signing_key: &SigningKey) -> String {
    STANDARD.encode(signing_key.verifying_key().as_bytes())
}

pub fn inspect_license_key(path: &Path) -> KeyStatusInfo {
    let path_str = path.display().to_string();
    if !path.exists() {
        return KeyStatusInfo {
            path: path_str,
            exists: false,
            valid: false,
            public_key: None,
            key_format: "Ed25519 PKCS#8 PEM (.twlic)".into(),
            permissions_ok: true,
            permissions_note: None,
            error: Some("License signing key not generated yet".into()),
        };
    }
    let (permissions_ok, permissions_note) = check_file_permissions(path);
    match fs::read_to_string(path) {
        Ok(raw) => match decode_pkcs8_pem(&raw) {
            Ok(sk) => KeyStatusInfo {
                path: path_str,
                exists: true,
                valid: true,
                public_key: Some(public_key_base64url(&sk)),
                key_format: "Ed25519 PKCS#8 PEM (.twlic)".into(),
                permissions_ok,
                permissions_note,
                error: None,
            },
            Err(e) => KeyStatusInfo {
                path: path_str,
                exists: true,
                valid: false,
                public_key: None,
                key_format: "Ed25519 PKCS#8 PEM (.twlic)".into(),
                permissions_ok,
                permissions_note,
                error: Some(e),
            },
        },
        Err(e) => KeyStatusInfo {
            path: path_str,
            exists: true,
            valid: false,
            public_key: None,
            key_format: "Ed25519 PKCS#8 PEM (.twlic)".into(),
            permissions_ok,
            permissions_note,
            error: Some(format!("Cannot read key file: {e}")),
        },
    }
}

pub fn inspect_publisher_key(path: &Path) -> KeyStatusInfo {
    let path_str = path.display().to_string();
    if !path.exists() {
        return KeyStatusInfo {
            path: path_str,
            exists: false,
            valid: false,
            public_key: None,
            key_format: "Ed25519 32-byte Raw Seed Base64 (.thoughtplugin)".into(),
            permissions_ok: true,
            permissions_note: None,
            error: Some("Publisher package signing key not generated yet".into()),
        };
    }
    let (permissions_ok, permissions_note) = check_file_permissions(path);
    match fs::read_to_string(path) {
        Ok(raw) => match decode_publisher_key(&raw) {
            Ok(sk) => KeyStatusInfo {
                path: path_str,
                exists: true,
                valid: true,
                public_key: Some(publisher_public_key_base64(&sk)),
                key_format: "Ed25519 32-byte Raw Seed Base64 (.thoughtplugin)".into(),
                permissions_ok,
                permissions_note,
                error: None,
            },
            Err(e) => KeyStatusInfo {
                path: path_str,
                exists: true,
                valid: false,
                public_key: None,
                key_format: "Ed25519 32-byte Raw Seed Base64 (.thoughtplugin)".into(),
                permissions_ok,
                permissions_note,
                error: Some(e),
            },
        },
        Err(e) => KeyStatusInfo {
            path: path_str,
            exists: true,
            valid: false,
            public_key: None,
            key_format: "Ed25519 32-byte Raw Seed Base64 (.thoughtplugin)".into(),
            permissions_ok,
            permissions_note,
            error: Some(format!("Cannot read key file: {e}")),
        },
    }
}

pub fn get_vault_status(
    license_key_path: &Path,
    publisher_key_path: &Path,
    plugins: &[ProPluginInfo],
) -> VaultStatus {
    let license_key = inspect_license_key(license_key_path);
    let publisher_key = inspect_publisher_key(publisher_key_path);

    let plugin_sync = plugins
        .iter()
        .filter(|plugin| plugin.requires_license)
        .map(|plugin| {
            let plugin_pub = plugin.license_pub.clone().filter(|s| parse_public_key_base64url(s).is_ok());
            let status = match (&license_key.public_key, &plugin_pub) {
                (Some(sk_pub), Some(p_pub)) if sk_pub == p_pub => "matched",
                (Some(_), Some(_)) => "mismatched",
                (Some(_), None) => "missing_plugin_pub",
                (None, _) => "missing_signing_key",
            };
            PluginKeySyncInfo {
                slug: plugin.slug.clone(),
                id: plugin.id.clone(),
                name: plugin.name.clone(),
                license_pub_path: plugin.license_pub_path.clone(),
                plugin_public_key: plugin_pub,
                status: status.into(),
            }
        })
        .collect();

    VaultStatus {
        license_key,
        publisher_key,
        plugin_sync,
    }
}

pub fn generate_license_key(
    key_path: &Path,
    workspace_root: Option<&Path>,
    overwrite: bool,
    sync_plugin_dir: Option<&Path>,
) -> Result<KeyStatusInfo, String> {
    ensure_outside_workspace(key_path, workspace_root)?;
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed).map_err(|e| format!("CSPRNG error: {e}"))?;
    let pem = encode_pkcs8_pem(&seed);
    write_secret_file(key_path, &pem, overwrite)?;

    if let Some(plugin_dir) = sync_plugin_dir {
        let sk = SigningKey::from_bytes(&seed);
        let pub_key = public_key_base64url(&sk);
        fs::write(plugin_dir.join("license.pub"), format!("{pub_key}\n"))
            .map_err(|e| format!("Generated key, but failed to write plugin license.pub: {e}"))?;
    }

    Ok(inspect_license_key(key_path))
}

pub fn sync_license_pub_to_plugin(key_path: &Path, plugin_dir: &Path) -> Result<String, String> {
    let raw = fs::read_to_string(key_path)
        .map_err(|e| format!("Cannot read license signing key {}: {e}", key_path.display()))?;
    let sk = decode_pkcs8_pem(&raw)?;
    let pub_key = public_key_base64url(&sk);
    let target = plugin_dir.join("license.pub");
    fs::write(&target, format!("{pub_key}\n"))
        .map_err(|e| format!("Failed to write {}: {e}", target.display()))?;
    Ok(pub_key)
}

pub fn generate_publisher_key(
    key_path: &Path,
    workspace_root: Option<&Path>,
    overwrite: bool,
) -> Result<KeyStatusInfo, String> {
    ensure_outside_workspace(key_path, workspace_root)?;
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed).map_err(|e| format!("CSPRNG error: {e}"))?;
    let text = encode_publisher_key(&seed);
    write_secret_file(key_path, &text, overwrite)?;
    Ok(inspect_publisher_key(key_path))
}

pub fn load_license_signing_key(path: &Path) -> Result<SigningKey, String> {
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("Cannot read license signing key at {}: {e}", path.display()))?;
    decode_pkcs8_pem(&raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn publisher_key_roundtrip_is_32_byte_base64() {
        let seed = [11u8; 32];
        let encoded = encode_publisher_key(&seed);
        let decoded = decode_publisher_key(&encoded).expect("decode publisher key");
        assert_eq!(decoded.to_bytes(), seed);
        assert_eq!(publisher_public_key_base64(&decoded).len(), 44);
    }

    #[test]
    fn rejects_license_pem_as_publisher_key() {
        let pem = encode_pkcs8_pem(&[3u8; 32]);
        let err = decode_publisher_key(&pem).unwrap_err();
        assert!(err.contains("PKCS#8 PEM"));
    }

    #[test]
    fn generates_both_keys_with_overwrite_guard() {
        let dir = tempdir().unwrap();
        let lic = dir.path().join("license-signing.key");
        let pubk = dir.path().join("package-signing.key");

        let s1 = generate_license_key(&lic, None, false, None).unwrap();
        assert!(s1.valid);
        assert!(s1.public_key.is_some());
        assert!(generate_license_key(&lic, None, false, None).is_err());

        let s2 = generate_publisher_key(&pubk, None, false).unwrap();
        assert!(s2.valid);
        assert!(s2.public_key.is_some());
        assert!(generate_publisher_key(&pubk, None, false).is_err());
    }
}
