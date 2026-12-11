//! Offline Ed25519 licensing engine — backed by the shared `tw-license` crate,
//! 100% compatible with `src/ThoughtWorks/scripts/license.ts` and `plugins/pro/browser-pro/{agent,wasm}`.

use chrono::{DateTime, Utc};
use ed25519_dalek::{SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use tw_license::{IssueOptions, LicenseError, VerifyOptions};
use uuid::Uuid;

#[cfg(test)]
pub use tw_license::DEFAULT_PRODUCT;
pub use tw_license::{
    LicensePayload, encode_pkcs8_pem, format_iso_millis, is_device_fingerprint,
    public_key_base64url,
};

const MAX_STUDIO_DURATION_DAYS: i64 = 36_500;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueLicenseRequest {
    pub product: String,
    pub licensee: String,
    pub days: Option<i64>,
    pub until: Option<String>,
    pub device: Option<String>,
    pub note: Option<String>,
    pub out_path: Option<String>,
    pub plugin_slug: Option<String>,
    pub key_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssuedLicenseRecord {
    pub id: String,
    pub product: String,
    pub licensee: String,
    pub issued_at: String,
    pub expires_at: String,
    pub device: Option<String>,
    pub token: String,
    pub file_path: Option<String>,
    pub note: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifyLicenseResult {
    pub valid: bool,
    pub status: String,
    pub message: String,
    pub payload: Option<LicensePayload>,
    pub remaining_days: Option<i64>,
    pub is_expired: bool,
}

/// Decodes a PKCS#8 PEM Ed25519 private key (v1 or v2) into an `ed25519_dalek::SigningKey`.
pub fn decode_pkcs8_pem(pem: &str) -> Result<SigningKey, String> {
    tw_license::decode_pkcs8_pem(pem).map_err(|e| e.to_string())
}

/// Parses an unpadded base64url 32-byte Ed25519 public key from `license.pub`.
pub fn parse_public_key_base64url(text: &str) -> Result<VerifyingKey, String> {
    tw_license::parse_public_key_base64url(text).map_err(|e| e.to_string())
}

/// Parses expiry from either positive `days` (1..=36500) or `until` (`YYYY-MM-DD`, UTC end-of-day).
#[cfg(test)]
pub fn resolve_expiry(
    days: Option<i64>,
    until: Option<&str>,
    now: DateTime<Utc>,
) -> Result<DateTime<Utc>, String> {
    if let Some(d) = days
        && (d <= 0 || d > MAX_STUDIO_DURATION_DAYS)
    {
        return Err("Duration must be between 1 and 36500 days".into());
    }
    tw_license::resolve_expiry(days, until, now).map_err(|e| e.to_string())
}

pub fn issue_token(
    signing_key: &SigningKey,
    expected_public_key: Option<&str>,
    product: &str,
    licensee: &str,
    days: Option<i64>,
    until: Option<&str>,
    device: Option<&str>,
    now: DateTime<Utc>,
) -> Result<(String, LicensePayload), String> {
    if let Some(d) = days
        && (d <= 0 || d > MAX_STUDIO_DURATION_DAYS)
    {
        return Err("Duration must be between 1 and 36500 days".into());
    }
    tw_license::issue_license(
        signing_key,
        expected_public_key,
        IssueOptions {
            product,
            licensee,
            days,
            until,
            device,
        },
        now,
    )
    .map_err(|e| e.to_string())
}

pub fn verify_token(
    token: &str,
    public_key_b64url: &str,
    expected_product: Option<&str>,
    expected_device: Option<&str>,
    now: DateTime<Utc>,
) -> VerifyLicenseResult {
    let normalized_device = expected_device.map(str::trim).filter(|s| !s.is_empty());
    let options = VerifyOptions::inspect(expected_product, normalized_device);

    match tw_license::verify_license(token, public_key_b64url, now, options) {
        Ok(payload) => {
            let remaining = tw_license::parse_rfc3339_strict(&payload.expires_at)
                .map(|expires| (expires - now).num_days());
            if payload.device.is_some() && normalized_device.is_none() {
                VerifyLicenseResult {
                    valid: true,
                    status: "valid_device_bound".into(),
                    message: "Signature valid (device-bound license; provide a device fingerprint to verify host binding)".into(),
                    payload: Some(payload),
                    remaining_days: remaining,
                    is_expired: false,
                }
            } else {
                VerifyLicenseResult {
                    valid: true,
                    status: "valid".into(),
                    message: "Valid Ed25519 Pro license".into(),
                    payload: Some(payload),
                    remaining_days: remaining,
                    is_expired: false,
                }
            }
        }
        Err(err) => {
            let diagnostic_payload = tw_license::decode_payload_unverified(token);
            let remaining = diagnostic_payload
                .as_ref()
                .and_then(|p| tw_license::parse_rfc3339_strict(&p.expires_at))
                .map(|expires| (expires - now).num_days());

            match err {
                LicenseError::Missing | LicenseError::Empty => VerifyLicenseResult {
                    valid: false,
                    status: "empty".into(),
                    message: "License token is empty".into(),
                    payload: None,
                    remaining_days: None,
                    is_expired: false,
                },
                LicenseError::TooLarge => VerifyLicenseResult {
                    valid: false,
                    status: "too_large".into(),
                    message: "License token exceeds 8192-byte limit".into(),
                    payload: None,
                    remaining_days: None,
                    is_expired: false,
                },
                LicenseError::Unconfigured => VerifyLicenseResult {
                    valid: false,
                    status: "unconfigured".into(),
                    message: tw_license::parse_public_key_base64url(public_key_b64url)
                        .err()
                        .map(|e| e.to_string())
                        .unwrap_or_else(|| err.to_string()),
                    payload: None,
                    remaining_days: None,
                    is_expired: false,
                },
                LicenseError::Format => VerifyLicenseResult {
                    valid: false,
                    status: "format".into(),
                    message: "Invalid license format: expected <payload>.<signature>".into(),
                    payload: None,
                    remaining_days: None,
                    is_expired: false,
                },
                LicenseError::Signature => VerifyLicenseResult {
                    valid: false,
                    status: "signature".into(),
                    message: "Ed25519 signature verification failed against this public key".into(),
                    payload: diagnostic_payload,
                    remaining_days: None,
                    is_expired: false,
                },
                LicenseError::Content => VerifyLicenseResult {
                    valid: false,
                    status: "content".into(),
                    message: "License claims failed schema validation".into(),
                    payload: diagnostic_payload,
                    remaining_days: None,
                    is_expired: false,
                },
                LicenseError::WrongProduct { actual, expected } => VerifyLicenseResult {
                    valid: false,
                    status: "wrong_product".into(),
                    message: format!("License product '{actual}' does not match expected '{expected}'"),
                    payload: diagnostic_payload,
                    remaining_days: None,
                    is_expired: false,
                },
                LicenseError::Period => VerifyLicenseResult {
                    valid: false,
                    status: "period".into(),
                    message: "License validity period is invalid (issued in future or expires before issue)".into(),
                    payload: diagnostic_payload,
                    remaining_days: None,
                    is_expired: false,
                },
                LicenseError::Expired { expires_at } => VerifyLicenseResult {
                    valid: false,
                    status: "expired".into(),
                    message: format!("License expired on {expires_at}"),
                    payload: diagnostic_payload,
                    remaining_days: remaining,
                    is_expired: true,
                },
                LicenseError::DeviceMismatch => VerifyLicenseResult {
                    valid: false,
                    status: "device_mismatch".into(),
                    message: "License is bound to a different device fingerprint".into(),
                    payload: diagnostic_payload,
                    remaining_days: remaining,
                    is_expired: false,
                },
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Local Issued License Ledger (~/.thoughtworks/pro/issued-ledger.json)
// ---------------------------------------------------------------------------

pub fn ledger_path() -> Result<PathBuf, String> {
    let home = dirs::home_dir().ok_or_else(|| "Cannot determine user home directory".to_string())?;
    Ok(home.join(".thoughtworks/pro/issued-ledger.json"))
}

pub fn load_ledger() -> Result<Vec<IssuedLicenseRecord>, String> {
    let path = ledger_path()?;
    if !path.exists() {
        return Ok(Vec::new());
    }
    let raw = fs::read_to_string(&path).map_err(|e| format!("Failed to read issued ledger: {e}"))?;
    serde_json::from_str(&raw).map_err(|e| format!("Failed to parse issued ledger: {e}"))
}

pub fn save_ledger(records: &[IssuedLicenseRecord]) -> Result<(), String> {
    let path = ledger_path()?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Failed to create ledger directory: {e}"))?;
    }
    let json = serde_json::to_string_pretty(records)
        .map_err(|e| format!("Failed to serialize ledger: {e}"))?;
    fs::write(&path, json).map_err(|e| format!("Failed to write ledger: {e}"))
}

pub fn append_ledger_record(
    payload: &LicensePayload,
    token: String,
    file_path: Option<String>,
    note: Option<String>,
) -> Result<IssuedLicenseRecord, String> {
    let mut records = load_ledger().unwrap_or_default();
    let record = IssuedLicenseRecord {
        id: Uuid::new_v4().to_string(),
        product: payload.product.clone(),
        licensee: payload.licensee.clone(),
        issued_at: payload.issued_at.clone(),
        expires_at: payload.expires_at.clone(),
        device: payload.device.clone(),
        token,
        file_path,
        note: note.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
        created_at: format_iso_millis(Utc::now()),
    };
    records.insert(0, record.clone());
    save_ledger(&records)?;
    Ok(record)
}

pub fn delete_ledger_record(id: &str) -> Result<Vec<IssuedLicenseRecord>, String> {
    let mut records = load_ledger()?;
    records.retain(|r| r.id != id);
    save_ledger(&records)?;
    Ok(records)
}

pub fn default_issued_dir() -> Result<PathBuf, String> {
    let home = dirs::home_dir().ok_or_else(|| "Cannot determine user home directory".to_string())?;
    Ok(home.join(".thoughtworks/pro/issued"))
}

pub fn sanitize_filename_part(input: &str) -> String {
    let cleaned: String = input
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
        .collect();
    let trimmed = cleaned.trim_matches('-');
    if trimmed.is_empty() {
        "license".into()
    } else {
        trimmed.chars().take(48).collect()
    }
}

pub fn save_token_file(path: &Path, token: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Failed to create output directory: {e}"))?;
    }
    fs::write(path, format!("{}\n", token.trim()))
        .map_err(|e| format!("Failed to write license file {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration, TimeZone};

    fn test_signing_key() -> SigningKey {
        SigningKey::from_bytes(&[7u8; 32])
    }

    #[test]
    fn pkcs8_pem_roundtrip_matches_rfc8410() {
        let seed = [42u8; 32];
        let pem = encode_pkcs8_pem(&seed);
        assert!(pem.starts_with("-----BEGIN PRIVATE KEY-----\n"));
        assert!(pem.ends_with("-----END PRIVATE KEY-----\n"));
        let decoded = decode_pkcs8_pem(&pem).expect("decode pem");
        assert_eq!(decoded.to_bytes(), seed);
    }

    #[test]
    fn issue_and_verify_roundtrip() {
        let key = test_signing_key();
        let pub_b64 = public_key_base64url(&key);
        assert_eq!(pub_b64.len(), 43);

        let now = Utc.with_ymd_and_hms(2026, 5, 1, 12, 0, 0).unwrap();
        let device = "a".repeat(64);
        let (token, payload) = issue_token(
            &key,
            Some(&pub_b64),
            DEFAULT_PRODUCT,
            "Acme Corp",
            Some(30),
            None,
            Some(&device),
            now,
        )
        .expect("issue");

        assert_eq!(payload.v, 1);
        assert_eq!(payload.licensee, "Acme Corp");
        assert_eq!(payload.device.as_deref(), Some(device.as_str()));

        let ok = verify_token(&token, &pub_b64, Some(DEFAULT_PRODUCT), Some(&device), now);
        assert!(ok.valid, "expected valid: {:?}", ok);
        assert_eq!(ok.remaining_days, Some(30));

        let wrong_dev = verify_token(&token, &pub_b64, Some(DEFAULT_PRODUCT), Some(&"b".repeat(64)), now);
        assert!(!wrong_dev.valid);
        assert_eq!(wrong_dev.status, "device_mismatch");

        let expired = verify_token(
            &token,
            &pub_b64,
            Some(DEFAULT_PRODUCT),
            Some(&device),
            now + Duration::days(31),
        );
        assert!(!expired.valid);
        assert_eq!(expired.status, "expired");
    }

    #[test]
    fn until_date_expires_at_next_utc_midnight() {
        let now = Utc.with_ymd_and_hms(2026, 5, 1, 10, 0, 0).unwrap();
        let exp = resolve_expiry(None, Some("2026-12-31"), now).unwrap();
        assert_eq!(exp.to_rfc3339(), "2027-01-01T00:00:00+00:00");
    }

    #[test]
    fn rejects_mismatched_public_key_before_issuing() {
        let key = test_signing_key();
        let other = SigningKey::from_bytes(&[9u8; 32]);
        let now = Utc.with_ymd_and_hms(2026, 5, 1, 12, 0, 0).unwrap();
        let err = issue_token(
            &key,
            Some(&public_key_base64url(&other)),
            DEFAULT_PRODUCT,
            "Acme",
            Some(30),
            None,
            None,
            now,
        )
        .unwrap_err();
        assert!(err.contains("does not match"));
    }

    #[test]
    fn cross_compatible_with_node_license_script() {
        use std::process::Command;

        let script = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../ThoughtWorks/scripts/license.ts");
        if !script.is_file() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let key_file = dir.path().join("license-signing.key");
        let pub_file = dir.path().join("license.pub");
        let rust_lic = dir.path().join("rust-issued.twlic");
        let node_lic = dir.path().join("node-issued.twlic");

        // 1. Rust generates PKCS#8 PEM key + base64url pubkey + .twlic token
        let sk = SigningKey::from_bytes(&[0x5au8; 32]);
        let pem = encode_pkcs8_pem(&sk.to_bytes());
        let pub_b64 = public_key_base64url(&sk);
        fs::write(&key_file, &pem).unwrap();
        fs::write(&pub_file, format!("{pub_b64}\n")).unwrap();

        let (token, _) = issue_token(
            &sk,
            Some(&pub_b64),
            DEFAULT_PRODUCT,
            "Cross Engine QA",
            Some(30),
            None,
            None,
            Utc::now(),
        )
        .unwrap();
        save_token_file(&rust_lic, &token).unwrap();

        // 2 & 3. Import `scripts/license.ts` directly in Node.js to cross-verify:
        //   - Rust PKCS#8 PEM -> Node readSigningKey + publicKeyText === Rust pub_b64
        //   - Rust-issued .twlic -> Node verifyLicense
        //   - Node issueLicense -> Rust verify_token
        let script_url = format!("file://{}", fs::canonicalize(&script).unwrap().display());
        let js = format!(
            r#"
import {{ readFileSync, writeFileSync }} from "node:fs";
import {{ createPrivateKey, createPublicKey }} from "node:crypto";
import {{ readLicensePublicKey, issueLicense, verifyLicense }} from {script_url:?};

const sk = createPrivateKey(readFileSync({key_path:?}, "utf8"));
const derivedPub = createPublicKey(sk).export({{ format: "jwk" }}).x;
if (derivedPub !== {pub_b64:?}) {{
  throw new Error(`Public key mismatch: node=${{derivedPub}} rust=${{{pub_b64:?}}}`);
}}
const pubObj = readLicensePublicKey(derivedPub);
const rustToken = readFileSync({rust_lic:?}, "utf8");
const verified = verifyLicense(rustToken, pubObj);
if (verified.licensee !== "Cross Engine QA") {{
  throw new Error(`Unexpected licensee: ${{verified.licensee}}`);
}}
const nodeToken = issueLicense({{ licensee: "Node Issued User", days: "14" }}, sk);
writeFileSync({node_lic:?}, nodeToken + "\n");
"#,
            script_url = script_url,
            key_path = key_file.to_str().unwrap(),
            pub_b64 = pub_b64,
            rust_lic = rust_lic.to_str().unwrap(),
            node_lic = node_lic.to_str().unwrap(),
        );

        let out = Command::new("node")
            .args(["--input-type=module", "-e", &js])
            .output()
            .expect("node cross-check");
        assert!(
            out.status.success(),
            "Node cross-check failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );

        let node_token = fs::read_to_string(&node_lic).unwrap();
        let res = verify_token(&node_token, &pub_b64, Some(DEFAULT_PRODUCT), None, Utc::now());
        assert!(res.valid, "Rust verify of Node-issued license failed: {:?}", res);
        assert_eq!(res.payload.unwrap().licensee, "Node Issued User");
    }
}
