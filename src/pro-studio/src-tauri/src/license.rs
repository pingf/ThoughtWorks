//! Offline Ed25519 licensing engine — 100% compatible with
//! `src/ThoughtWorks/scripts/license.ts` and `plugins/pro/browser-pro/{agent,wasm}`.

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[cfg(test)]
pub const DEFAULT_PRODUCT: &str = "thoughtworks.browser-pro";
pub const MAX_LICENSE_BYTES: usize = 8192;

/// RFC 8410 PKCS#8 v1 DER header for an Ed25519 private key (16 bytes) followed by 32-byte seed.
const PKCS8_ED25519_V1_PREFIX: [u8; 16] = [
    0x30, 0x2e, // SEQUENCE (46 bytes)
    0x02, 0x01, 0x00, // INTEGER 0 (v1)
    0x30, 0x05, // SEQUENCE (5 bytes)
    0x06, 0x03, 0x2b, 0x65, 0x70, // OID 1.3.101.112 (id-Ed25519)
    0x04, 0x22, // OCTET STRING (34 bytes)
    0x04, 0x20, // inner OCTET STRING (32 bytes)
];

/// Common OID + private-key OCTET STRING marker shared by PKCS#8 v1 and v2 Ed25519 keys.
const ED25519_OID_AND_KEY_MARKER: [u8; 9] = [
    0x06, 0x03, 0x2b, 0x65, 0x70, // OID 1.3.101.112
    0x04, 0x22, // OCTET STRING (34)
    0x04, 0x20, // inner OCTET STRING (32)
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LicensePayload {
    pub v: u32,
    pub product: String,
    pub licensee: String,
    pub issued_at: String,
    pub expires_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
}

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

/// Encodes a 32-byte Ed25519 seed as RFC 8410 PKCS#8 v1 PEM (`-----BEGIN PRIVATE KEY-----`),
/// matching Node.js `crypto.generateKeyPairSync("ed25519").privateKey.export({ type: "pkcs8", format: "pem" })`.
pub fn encode_pkcs8_pem(seed: &[u8; 32]) -> String {
    let mut der = Vec::with_capacity(48);
    der.extend_from_slice(&PKCS8_ED25519_V1_PREFIX);
    der.extend_from_slice(seed);
    let b64 = STANDARD.encode(&der);
    let mut pem = String::from("-----BEGIN PRIVATE KEY-----\n");
    for chunk in b64.as_bytes().chunks(64) {
        pem.push_str(std::str::from_utf8(chunk).expect("base64 is ascii"));
        pem.push('\n');
    }
    pem.push_str("-----END PRIVATE KEY-----\n");
    pem
}

/// Decodes a PKCS#8 PEM Ed25519 private key (v1 or v2) into an `ed25519_dalek::SigningKey`.
pub fn decode_pkcs8_pem(pem: &str) -> Result<SigningKey, String> {
    let trimmed = pem.trim();
    if !trimmed.contains("-----BEGIN PRIVATE KEY-----") || !trimmed.contains("-----END PRIVATE KEY-----") {
        return Err("Invalid PKCS#8 PEM format: missing PRIVATE KEY header/footer".into());
    }
    let b64: String = trimmed
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("-----"))
        .collect();
    let der = STANDARD
        .decode(b64.as_bytes())
        .map_err(|e| format!("Invalid base64 in PKCS#8 PEM: {e}"))?;

    let pos = der
        .windows(ED25519_OID_AND_KEY_MARKER.len())
        .position(|w| w == ED25519_OID_AND_KEY_MARKER)
        .ok_or_else(|| "PEM file is not an Ed25519 PKCS#8 private key".to_string())?;

    let seed_start = pos + ED25519_OID_AND_KEY_MARKER.len();
    let seed_end = seed_start + 32;
    if der.len() < seed_end {
        return Err("Truncated Ed25519 private key payload".into());
    }
    let seed: [u8; 32] = der[seed_start..seed_end]
        .try_into()
        .map_err(|_| "Invalid Ed25519 seed length".to_string())?;
    Ok(SigningKey::from_bytes(&seed))
}

/// Returns the unpadded base64url 32-byte public key stored in `license.pub`.
pub fn public_key_base64url(signing_key: &SigningKey) -> String {
    URL_SAFE_NO_PAD.encode(signing_key.verifying_key().as_bytes())
}

/// Parses an unpadded base64url 32-byte Ed25519 public key from `license.pub`.
pub fn parse_public_key_base64url(text: &str) -> Result<VerifyingKey, String> {
    let clean = text.trim();
    if clean.is_empty() || clean.starts_with("REPLACE_") {
        return Err("License public key is not configured".into());
    }
    let raw = URL_SAFE_NO_PAD
        .decode(clean.as_bytes())
        .map_err(|_| "Invalid base64url public key".to_string())?;
    let bytes: [u8; 32] = raw
        .try_into()
        .map_err(|_| "Expected 32-byte Ed25519 public key".to_string())?;
    VerifyingKey::from_bytes(&bytes).map_err(|_| "Invalid Ed25519 public key bytes".into())
}

pub fn is_device_fingerprint(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Parses expiry from either positive `days` or `until` (`YYYY-MM-DD`, UTC end-of-day = next day 00:00:00Z).
pub fn resolve_expiry(days: Option<i64>, until: Option<&str>, now: DateTime<Utc>) -> Result<DateTime<Utc>, String> {
    match (days, until.map(str::trim).filter(|s| !s.is_empty())) {
        (Some(_), Some(_)) => Err("Choose either duration (days) or expiry date (until), not both".into()),
        (None, None) => Err("Specify either duration in days or an expiry date (YYYY-MM-DD)".into()),
        (Some(d), None) => {
            if d <= 0 || d > 36500 {
                return Err("Duration must be between 1 and 36500 days".into());
            }
            Ok(now + Duration::days(d))
        }
        (None, Some(date_str)) => {
            let date = NaiveDate::parse_from_str(date_str, "%Y-%m-%d")
                .map_err(|_| "Expiry date must use YYYY-MM-DD format".to_string())?;
            let next_day = date
                .succ_opt()
                .ok_or_else(|| "Expiry date out of range".to_string())?;
            let dt = Utc
                .from_utc_datetime(&next_day.and_hms_opt(0, 0, 0).expect("valid midnight"));
            if dt <= now {
                return Err("Expiry date must be in the future".into());
            }
            Ok(dt)
        }
    }
}

/// Formats UTC timestamps identically to JS `Date.prototype.toISOString()` (`YYYY-MM-DDTHH:MM:SS.sssZ`).
fn format_iso_millis(dt: DateTime<Utc>) -> String {
    dt.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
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
    let product = product.trim();
    if product.is_empty() {
        return Err("Product ID is required".into());
    }
    let licensee = licensee.trim();
    if licensee.is_empty() {
        return Err("Licensee name is required".into());
    }
    let normalized_device = match device.map(str::trim).filter(|s| !s.is_empty()) {
        Some(d) => {
            if !is_device_fingerprint(d) {
                return Err("Device fingerprint must be a 64-character lowercase hex SHA-256 string".into());
            }
            Some(d.to_string())
        }
        None => None,
    };

    if let Some(expected) = expected_public_key {
        let actual = public_key_base64url(signing_key);
        if actual != expected.trim() {
            return Err(format!(
                "Signing key public key ({actual}) does not match plugin license.pub ({}). Sync license.pub or select the matching signing key first.",
                expected.trim()
            ));
        }
    }

    let expires = resolve_expiry(days, until, now)?;
    let payload = LicensePayload {
        v: 1,
        product: product.to_string(),
        licensee: licensee.to_string(),
        issued_at: format_iso_millis(now),
        expires_at: format_iso_millis(expires),
        device: normalized_device,
    };

    let bytes = serde_json::to_vec(&payload).map_err(|e| format!("Failed to serialize license: {e}"))?;
    let sig = signing_key.sign(&bytes);
    let token = format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(&bytes),
        URL_SAFE_NO_PAD.encode(sig.to_bytes())
    );
    if token.len() > MAX_LICENSE_BYTES {
        return Err("Generated license exceeds maximum allowed size (8192 bytes)".into());
    }
    Ok((token, payload))
}

pub fn verify_token(
    token: &str,
    public_key_b64url: &str,
    expected_product: Option<&str>,
    expected_device: Option<&str>,
    now: DateTime<Utc>,
) -> VerifyLicenseResult {
    let token = token.trim();
    if token.is_empty() {
        return VerifyLicenseResult {
            valid: false,
            status: "empty".into(),
            message: "License token is empty".into(),
            payload: None,
            remaining_days: None,
            is_expired: false,
        };
    }
    if token.len() > MAX_LICENSE_BYTES {
        return VerifyLicenseResult {
            valid: false,
            status: "too_large".into(),
            message: "License token exceeds 8192-byte limit".into(),
            payload: None,
            remaining_days: None,
            is_expired: false,
        };
    }

    let verifying_key = match parse_public_key_base64url(public_key_b64url) {
        Ok(k) => k,
        Err(msg) => {
            return VerifyLicenseResult {
                valid: false,
                status: "unconfigured".into(),
                message: msg,
                payload: None,
                remaining_days: None,
                is_expired: false,
            };
        }
    };

    let mut parts = token.split('.');
    let (Some(payload_b64), Some(sig_b64), None) = (parts.next(), parts.next(), parts.next()) else {
        return VerifyLicenseResult {
            valid: false,
            status: "format".into(),
            message: "Invalid license format: expected <payload>.<signature>".into(),
            payload: None,
            remaining_days: None,
            is_expired: false,
        };
    };

    let payload_bytes = match URL_SAFE_NO_PAD.decode(payload_b64.as_bytes()) {
        Ok(b) => b,
        Err(_) => {
            return VerifyLicenseResult {
                valid: false,
                status: "format".into(),
                message: "Invalid base64url payload encoding".into(),
                payload: None,
                remaining_days: None,
                is_expired: false,
            };
        }
    };

    let sig_bytes = match URL_SAFE_NO_PAD.decode(sig_b64.as_bytes()) {
        Ok(b) => b,
        Err(_) => {
            return VerifyLicenseResult {
                valid: false,
                status: "signature".into(),
                message: "Invalid base64url signature encoding".into(),
                payload: None,
                remaining_days: None,
                is_expired: false,
            };
        }
    };

    // Parse payload for diagnostic inspection even if signature fails
    let parsed_payload = serde_json::from_slice::<LicensePayload>(&payload_bytes).ok();

    let signature = match Signature::try_from(sig_bytes.as_slice()) {
        Ok(s) => s,
        Err(_) => {
            return VerifyLicenseResult {
                valid: false,
                status: "signature".into(),
                message: "Signature must be 64 bytes".into(),
                payload: parsed_payload,
                remaining_days: None,
                is_expired: false,
            };
        }
    };

    if verifying_key.verify_strict(&payload_bytes, &signature).is_err() {
        return VerifyLicenseResult {
            valid: false,
            status: "signature".into(),
            message: "Ed25519 signature verification failed against this public key".into(),
            payload: parsed_payload,
            remaining_days: None,
            is_expired: false,
        };
    }

    let Some(payload) = parsed_payload else {
        return VerifyLicenseResult {
            valid: false,
            status: "content".into(),
            message: "Signed payload is not valid license JSON".into(),
            payload: None,
            remaining_days: None,
            is_expired: false,
        };
    };

    if payload.v != 1
        || payload.licensee.trim().is_empty()
        || payload.device.as_deref().is_some_and(|d| !is_device_fingerprint(d))
    {
        return VerifyLicenseResult {
            valid: false,
            status: "content".into(),
            message: "License claims failed schema validation".into(),
            payload: Some(payload),
            remaining_days: None,
            is_expired: false,
        };
    }

    if let Some(expected_prod) = expected_product.map(str::trim).filter(|s| !s.is_empty())
        && payload.product != expected_prod
    {
        return VerifyLicenseResult {
            valid: false,
            status: "wrong_product".into(),
            message: format!(
                "License product '{}' does not match expected '{}'",
                payload.product, expected_prod
            ),
            payload: Some(payload),
            remaining_days: None,
            is_expired: false,
        };
    }

    let issued = match DateTime::parse_from_rfc3339(&payload.issued_at) {
        Ok(dt) => dt.with_timezone(&Utc),
        Err(_) => {
            return VerifyLicenseResult {
                valid: false,
                status: "period".into(),
                message: "Invalid issuedAt timestamp".into(),
                payload: Some(payload),
                remaining_days: None,
                is_expired: false,
            };
        }
    };

    let expires = match DateTime::parse_from_rfc3339(&payload.expires_at) {
        Ok(dt) => dt.with_timezone(&Utc),
        Err(_) => {
            return VerifyLicenseResult {
                valid: false,
                status: "period".into(),
                message: "Invalid expiresAt timestamp".into(),
                payload: Some(payload),
                remaining_days: None,
                is_expired: false,
            };
        }
    };

    if issued > now || expires <= issued {
        return VerifyLicenseResult {
            valid: false,
            status: "period".into(),
            message: "License validity period is invalid (issued in future or expires before issue)".into(),
            payload: Some(payload),
            remaining_days: None,
            is_expired: false,
        };
    }

    let remaining = (expires - now).num_days();
    if expires <= now {
        return VerifyLicenseResult {
            valid: false,
            status: "expired".into(),
            message: format!("License expired on {}", payload.expires_at),
            payload: Some(payload),
            remaining_days: Some(remaining),
            is_expired: true,
        };
    }

    if let Some(bound) = &payload.device {
        match expected_device.map(str::trim).filter(|s| !s.is_empty()) {
            Some(actual) if actual == bound => {}
            Some(_) => {
                return VerifyLicenseResult {
                    valid: false,
                    status: "device_mismatch".into(),
                    message: "License is bound to a different device fingerprint".into(),
                    payload: Some(payload),
                    remaining_days: Some(remaining),
                    is_expired: false,
                };
            }
            None => {
                return VerifyLicenseResult {
                    valid: true,
                    status: "valid_device_bound".into(),
                    message: "Signature valid (device-bound license; provide a device fingerprint to verify host binding)".into(),
                    payload: Some(payload),
                    remaining_days: Some(remaining),
                    is_expired: false,
                };
            }
        }
    }

    VerifyLicenseResult {
        valid: true,
        status: "valid".into(),
        message: "Valid Ed25519 Pro license".into(),
        payload: Some(payload),
        remaining_days: Some(remaining),
        is_expired: false,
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
