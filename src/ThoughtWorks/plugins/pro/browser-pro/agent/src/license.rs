//! Offline Ed25519 license (plan §3.1): `base64url(json) "." base64url(signature)`.
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Utc};
use ed25519_dalek::{Signature, VerifyingKey};
use serde::Deserialize;
use std::fmt;
use std::path::Path;

pub const PRODUCT: &str = "thoughtworks.browser-pro";
pub const FILE_NAME: &str = "license.twlic";
pub const PUBLIC_KEY: &str = include_str!(concat!(env!("OUT_DIR"), "/license.pub"));
const MAX_LICENSE_BYTES: usize = 8192;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct License {
    pub v: u32,
    pub product: String,
    pub licensee: String,
    pub issued_at: String,
    pub expires_at: String,
    #[serde(default)]
    pub device: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LicenseError {
    Missing,
    Unconfigured,
    TooLarge,
    Format,
    Signature,
    Content,
    Period,
    Expired,
    Device,
}

impl fmt::Display for LicenseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Missing => "No Browser Pro license is installed",
            Self::Unconfigured => "The license public key is unconfigured",
            Self::TooLarge => "The license file is too large",
            Self::Format => "Invalid license format",
            Self::Signature => "Invalid license signature",
            Self::Content => "Invalid Browser Pro license",
            Self::Period => "The license validity period is invalid",
            Self::Expired => "The license has expired",
            Self::Device => "The license belongs to another device",
        })
    }
}

impl std::error::Error for LicenseError {}

/// Verifies `token` against `public` (unpadded base64url Ed25519 key). `device` is
/// this machine's fingerprint; a license bound to another device is rejected.
pub fn verify(token: &str, public: &str, now: DateTime<Utc>, device: Option<&str>) -> Result<License, LicenseError> {
    let token = token.trim();
    if token.len() > MAX_LICENSE_BYTES {
        return Err(LicenseError::TooLarge);
    }
    let raw_key: [u8; 32] = URL_SAFE_NO_PAD
        .decode(public.trim())
        .ok()
        .and_then(|key| key.try_into().ok())
        .ok_or(LicenseError::Unconfigured)?;
    let key = VerifyingKey::from_bytes(&raw_key).map_err(|_| LicenseError::Unconfigured)?;

    let mut parts = token.split('.');
    let (Some(payload), Some(signature), None) = (parts.next(), parts.next(), parts.next()) else {
        return Err(LicenseError::Format);
    };
    let bytes = URL_SAFE_NO_PAD.decode(payload).map_err(|_| LicenseError::Format)?;
    let signature = URL_SAFE_NO_PAD.decode(signature).map_err(|_| LicenseError::Format)?;
    let signature = Signature::try_from(signature.as_slice()).map_err(|_| LicenseError::Signature)?;
    key.verify_strict(&bytes, &signature).map_err(|_| LicenseError::Signature)?;

    let license: License = serde_json::from_slice(&bytes).map_err(|_| LicenseError::Content)?;
    if license.v != 1
        || license.product != PRODUCT
        || license.licensee.trim().is_empty()
        || license.device.as_deref().is_some_and(|d| !is_fingerprint(d))
    {
        return Err(LicenseError::Content);
    }
    let issued = DateTime::parse_from_rfc3339(&license.issued_at).map_err(|_| LicenseError::Period)?;
    let expires = DateTime::parse_from_rfc3339(&license.expires_at).map_err(|_| LicenseError::Period)?;
    if issued > now || expires <= issued {
        return Err(LicenseError::Period);
    }
    if expires <= now {
        return Err(LicenseError::Expired);
    }
    if let Some(bound) = &license.device
        && device != Some(bound.as_str())
    {
        return Err(LicenseError::Device);
    }
    Ok(license)
}

/// Reads and verifies `$TW_PLUGIN_DATA_DIR/license.twlic`.
pub fn load(data_dir: &Path, public: &str, now: DateTime<Utc>, device: Option<&str>) -> Result<License, LicenseError> {
    match std::fs::read_to_string(data_dir.join(FILE_NAME)) {
        Ok(token) => verify(&token, public, now, device),
        Err(_) => Err(LicenseError::Missing),
    }
}

pub fn is_fingerprint(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use chrono::Duration;
    use ed25519_dalek::{Signer, SigningKey};
    use serde_json::{Value, json};

    pub fn key() -> SigningKey {
        SigningKey::from_bytes(&[7; 32])
    }

    pub fn public() -> String {
        URL_SAFE_NO_PAD.encode(key().verifying_key().as_bytes())
    }

    pub fn sign(payload: &Value) -> String {
        let bytes = serde_json::to_vec(payload).unwrap();
        let signature = key().sign(&bytes);
        format!("{}.{}", URL_SAFE_NO_PAD.encode(&bytes), URL_SAFE_NO_PAD.encode(signature.to_bytes()))
    }

    pub fn payload(now: DateTime<Utc>, days: i64) -> Value {
        json!({
            "v": 1,
            "product": PRODUCT,
            "licensee": "Acme",
            "issuedAt": (now - Duration::days(1)).to_rfc3339(),
            "expiresAt": (now + Duration::days(days)).to_rfc3339(),
        })
    }

    #[test]
    fn accepts_a_valid_license() {
        let now = Utc::now();
        let license = verify(&sign(&payload(now, 30)), &public(), now, None).unwrap();
        assert_eq!(license.licensee, "Acme");
        assert_eq!(license.device, None);
    }

    #[test]
    fn rejects_expired_licenses() {
        let now = Utc::now();
        let token = sign(&payload(now, 30));
        let later = now + Duration::days(31);
        assert_eq!(verify(&token, &public(), later, None), Err(LicenseError::Expired));
    }

    #[test]
    fn rejects_licenses_issued_in_the_future_or_inverted() {
        let now = Utc::now();
        let mut value = payload(now, 30);
        value["issuedAt"] = json!((now + Duration::days(2)).to_rfc3339());
        assert_eq!(verify(&sign(&value), &public(), now, None), Err(LicenseError::Period));
    }

    #[test]
    fn rejects_tampered_payload_and_signature() {
        let now = Utc::now();
        let token = sign(&payload(now, 30));
        let (body, signature) = token.split_once('.').unwrap();

        let mut forged = payload(now, 3650);
        forged["licensee"] = json!("Mallory");
        let forged_body = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&forged).unwrap());
        assert_eq!(verify(&format!("{forged_body}.{signature}"), &public(), now, None), Err(LicenseError::Signature));

        let mut raw = URL_SAFE_NO_PAD.decode(signature).unwrap();
        raw[0] ^= 1;
        let flipped = URL_SAFE_NO_PAD.encode(raw);
        assert_eq!(verify(&format!("{body}.{flipped}"), &public(), now, None), Err(LicenseError::Signature));

        let other = URL_SAFE_NO_PAD.encode(SigningKey::from_bytes(&[9; 32]).verifying_key().as_bytes());
        assert_eq!(verify(&token, &other, now, None), Err(LicenseError::Signature));
    }

    #[test]
    fn rejects_malformed_tokens_and_keys() {
        let now = Utc::now();
        for token in ["", "abc", "a.b.c", "!!.??"] {
            assert_eq!(verify(token, &public(), now, None), Err(LicenseError::Format), "{token}");
        }
        let token = sign(&payload(now, 30));
        assert_eq!(verify(&token, "UNCONFIGURED", now, None), Err(LicenseError::Unconfigured));
        assert_eq!(verify(&"a".repeat(MAX_LICENSE_BYTES + 1), &public(), now, None), Err(LicenseError::TooLarge));
    }

    #[test]
    fn rejects_wrong_product_and_version() {
        let now = Utc::now();
        let mut value = payload(now, 30);
        value["product"] = json!("thoughtworks.other");
        assert_eq!(verify(&sign(&value), &public(), now, None), Err(LicenseError::Content));
        let mut value = payload(now, 30);
        value["v"] = json!(2);
        assert_eq!(verify(&sign(&value), &public(), now, None), Err(LicenseError::Content));
    }

    #[test]
    fn checks_device_binding() {
        let now = Utc::now();
        let mine = "a".repeat(64);
        let mut value = payload(now, 30);
        value["device"] = json!(mine);
        let token = sign(&value);
        assert!(verify(&token, &public(), now, Some(&mine)).is_ok());
        assert_eq!(verify(&token, &public(), now, Some(&"b".repeat(64))), Err(LicenseError::Device));
        assert_eq!(verify(&token, &public(), now, None), Err(LicenseError::Device));
        value["device"] = json!("NOT-HEX");
        assert_eq!(verify(&sign(&value), &public(), now, Some(&mine)), Err(LicenseError::Content));
    }

    #[test]
    fn loads_from_the_data_dir() {
        let dir = tempfile::tempdir().unwrap();
        let now = Utc::now();
        assert_eq!(load(dir.path(), &public(), now, None), Err(LicenseError::Missing));
        std::fs::write(dir.path().join(FILE_NAME), format!("{}\n", sign(&payload(now, 1)))).unwrap();
        assert!(load(dir.path(), &public(), now, None).is_ok());
    }
}
