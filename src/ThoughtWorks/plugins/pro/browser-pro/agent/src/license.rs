//! Offline Ed25519 license (plan §3.1): `base64url(json) "." base64url(signature)`.
//! Delegates cryptographic verification and schema/time/device checks to the shared `tw-license` crate.
use chrono::{DateTime, Utc};
use std::fmt;
use std::path::Path;
use tw_license::{LicenseError as CoreError, VerifyOptions};

pub use tw_license::{
    DEFAULT_PRODUCT as PRODUCT, LICENSE_FILE_NAME as FILE_NAME, LicensePayload as License,
};
#[cfg(test)]
pub use tw_license::is_device_fingerprint as is_fingerprint;

pub const PUBLIC_KEY: &str = include_str!(concat!(env!("OUT_DIR"), "/license.pub"));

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

impl From<CoreError> for LicenseError {
    fn from(error: CoreError) -> Self {
        match error {
            CoreError::Missing => Self::Missing,
            CoreError::Unconfigured => Self::Unconfigured,
            CoreError::TooLarge => Self::TooLarge,
            CoreError::Empty | CoreError::Format => Self::Format,
            CoreError::Signature => Self::Signature,
            CoreError::Content | CoreError::WrongProduct { .. } => Self::Content,
            CoreError::Period => Self::Period,
            CoreError::Expired { .. } => Self::Expired,
            CoreError::DeviceMismatch => Self::Device,
        }
    }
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
    tw_license::verify_license(token, public, now, VerifyOptions::strict(PRODUCT, device)).map_err(LicenseError::from)
}

/// Reads and verifies `$TW_PLUGIN_DATA_DIR/license.twlic`.
pub fn load(data_dir: &Path, public: &str, now: DateTime<Utc>, device: Option<&str>) -> Result<License, LicenseError> {
    match std::fs::read_to_string(data_dir.join(FILE_NAME)) {
        Ok(token) => verify(&token, public, now, device),
        Err(_) => Err(LicenseError::Missing),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use chrono::Duration;
    use serde_json::{Value, json};
    use tw_license::{MAX_LICENSE_BYTES, Signer, SigningKey};

    pub fn key() -> SigningKey {
        SigningKey::from_bytes(&[7; 32])
    }

    pub fn public() -> String {
        tw_license::public_key_base64url(&key())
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

        let other = tw_license::public_key_base64url(&SigningKey::from_bytes(&[9; 32]));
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
