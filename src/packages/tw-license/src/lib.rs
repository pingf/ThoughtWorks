//! Shared offline Ed25519 licensing engine for ThoughtWorks Pro plugins,
//! Pro Studio, and `scripts/license.ts`.
//!
//! Wire format:
//! `base64url_nopad(canonical_utf8_json) "." base64url_nopad(ed25519_sig_64bytes)`

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use std::fmt;

pub use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};

pub const LICENSE_VERSION: u32 = 1;
pub const DEFAULT_PRODUCT: &str = "thoughtworks.browser-pro";
pub const LICENSE_FILE_NAME: &str = "license.twlic";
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

/// Canonical JSON license payload.
///
/// Field declaration order is significant because Ed25519 signs the serialized UTF-8 JSON bytes
/// and `scripts/license.ts` serializes keys in this exact order (`v`, `product`, `licensee`,
/// `issuedAt`, `expiresAt`, optional `device`).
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

/// How [`verify_license`] checks the optional `device` binding claim on a license.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceCheck<'a> {
    /// Runtime enforcement (e.g. `tw-browser-agent`): if the license is bound to a device,
    /// `Some(actual)` MUST match the bound fingerprint; `None` is rejected.
    Strict(Option<&'a str>),
    /// Diagnostic / CLI mode (e.g. `scripts/license.ts`, Pro Studio): if both the license and
    /// caller specify a device, they must match; omitting the caller device skips the comparison.
    IfProvided(Option<&'a str>),
    /// Do not compare device claims (e.g. WASM plugin before delegating device check to sidecar).
    Skip,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerifyOptions<'a> {
    pub expected_product: Option<&'a str>,
    pub device_check: DeviceCheck<'a>,
}

impl<'a> VerifyOptions<'a> {
    pub const fn strict(product: &'a str, device: Option<&'a str>) -> Self {
        Self {
            expected_product: Some(product),
            device_check: DeviceCheck::Strict(device),
        }
    }

    pub const fn inspect(expected_product: Option<&'a str>, expected_device: Option<&'a str>) -> Self {
        Self {
            expected_product,
            device_check: DeviceCheck::IfProvided(expected_device),
        }
    }

    pub const fn without_device(expected_product: Option<&'a str>) -> Self {
        Self {
            expected_product,
            device_check: DeviceCheck::Skip,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IssueOptions<'a> {
    pub product: &'a str,
    pub licensee: &'a str,
    pub days: Option<i64>,
    pub until: Option<&'a str>,
    pub device: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyError {
    Unconfigured,
    InvalidBase64Url,
    InvalidLength,
    InvalidPublicKey,
    InvalidPemFormat,
    InvalidPemBase64(String),
    NotEd25519Pkcs8,
    TruncatedKey,
}

impl fmt::Display for KeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unconfigured => f.write_str("License public key is not configured"),
            Self::InvalidBase64Url => f.write_str("Invalid base64url public key"),
            Self::InvalidLength => f.write_str("Expected 32-byte Ed25519 public key"),
            Self::InvalidPublicKey => f.write_str("Invalid Ed25519 public key bytes"),
            Self::InvalidPemFormat => {
                f.write_str("Invalid PKCS#8 PEM format: missing PRIVATE KEY header/footer")
            }
            Self::InvalidPemBase64(err) => write!(f, "Invalid base64 in PKCS#8 PEM: {err}"),
            Self::NotEd25519Pkcs8 => f.write_str("PEM file is not an Ed25519 PKCS#8 private key"),
            Self::TruncatedKey => f.write_str("Truncated Ed25519 private key payload"),
        }
    }
}

impl std::error::Error for KeyError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IssueError {
    MissingProduct,
    MissingLicensee,
    AmbiguousExpiry,
    MissingExpiry,
    InvalidDays,
    InvalidUntilDate,
    ExpiryNotInFuture,
    ExpiryOutOfRange,
    InvalidDeviceFingerprint,
    PublicKeyMismatch { actual: String, expected: String },
    TokenTooLarge,
    Serialize(String),
}

impl fmt::Display for IssueError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingProduct => f.write_str("Product ID is required"),
            Self::MissingLicensee => f.write_str("Licensee name is required"),
            Self::AmbiguousExpiry => {
                f.write_str("Choose either duration (days) or expiry date (until), not both")
            }
            Self::MissingExpiry => {
                f.write_str("Specify either duration in days or an expiry date (YYYY-MM-DD)")
            }
            Self::InvalidDays => f.write_str("Duration in days must be a positive integer"),
            Self::InvalidUntilDate => f.write_str("Expiry date must use a valid UTC YYYY-MM-DD format"),
            Self::ExpiryNotInFuture => f.write_str("Expiry date must be in the future"),
            Self::ExpiryOutOfRange => f.write_str("The license expiry must be a future RFC3339 date"),
            Self::InvalidDeviceFingerprint => {
                f.write_str("Device fingerprint must be a 64-character lowercase hex SHA-256 string")
            }
            Self::PublicKeyMismatch { actual, expected } => write!(
                f,
                "Signing key public key ({actual}) does not match plugin license.pub ({expected}). Sync license.pub or select the matching signing key first."
            ),
            Self::TokenTooLarge => {
                f.write_str("Generated license exceeds maximum allowed size (8192 bytes)")
            }
            Self::Serialize(err) => write!(f, "Failed to serialize license: {err}"),
        }
    }
}

impl std::error::Error for IssueError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LicenseError {
    Missing,
    Empty,
    Unconfigured,
    TooLarge,
    Format,
    Signature,
    Content,
    WrongProduct { actual: String, expected: String },
    Period,
    Expired { expires_at: String },
    DeviceMismatch,
}

impl fmt::Display for LicenseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => f.write_str("No Browser Pro license is installed"),
            Self::Empty => f.write_str("License token is empty"),
            Self::Unconfigured => f.write_str("The license public key is unconfigured"),
            Self::TooLarge => f.write_str("The license file is too large"),
            Self::Format => f.write_str("Invalid license format"),
            Self::Signature => f.write_str("Invalid license signature"),
            Self::Content => f.write_str("Invalid Browser Pro license"),
            Self::WrongProduct { actual, expected } => {
                write!(f, "License product '{actual}' does not match expected '{expected}'")
            }
            Self::Period => f.write_str("The license validity period is invalid"),
            Self::Expired { .. } => f.write_str("The license has expired"),
            Self::DeviceMismatch => f.write_str("The license belongs to another device"),
        }
    }
}

impl std::error::Error for LicenseError {}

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

/// Decodes a PKCS#8 PEM Ed25519 private key (v1 or v2) into an [`SigningKey`].
pub fn decode_pkcs8_pem(pem: &str) -> Result<SigningKey, KeyError> {
    let trimmed = pem.trim();
    if !trimmed.contains("-----BEGIN PRIVATE KEY-----") || !trimmed.contains("-----END PRIVATE KEY-----") {
        return Err(KeyError::InvalidPemFormat);
    }
    let b64: String = trimmed
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("-----"))
        .collect();
    let der = STANDARD
        .decode(b64.as_bytes())
        .map_err(|e| KeyError::InvalidPemBase64(e.to_string()))?;

    let pos = der
        .windows(ED25519_OID_AND_KEY_MARKER.len())
        .position(|w| w == ED25519_OID_AND_KEY_MARKER)
        .ok_or(KeyError::NotEd25519Pkcs8)?;

    let seed_start = pos + ED25519_OID_AND_KEY_MARKER.len();
    let seed_end = seed_start + 32;
    if der.len() < seed_end {
        return Err(KeyError::TruncatedKey);
    }
    let seed: [u8; 32] = der[seed_start..seed_end]
        .try_into()
        .map_err(|_| KeyError::TruncatedKey)?;
    Ok(SigningKey::from_bytes(&seed))
}

/// Returns the unpadded base64url 32-byte public key stored in `license.pub`.
pub fn public_key_base64url(signing_key: &SigningKey) -> String {
    URL_SAFE_NO_PAD.encode(signing_key.verifying_key().as_bytes())
}

/// Parses an unpadded base64url 32-byte Ed25519 public key from `license.pub`.
pub fn parse_public_key_base64url(text: &str) -> Result<VerifyingKey, KeyError> {
    let clean = text.trim();
    if clean.is_empty() || clean == "UNCONFIGURED" || clean.starts_with("REPLACE_") {
        return Err(KeyError::Unconfigured);
    }
    let raw = URL_SAFE_NO_PAD
        .decode(clean.as_bytes())
        .map_err(|_| KeyError::InvalidBase64Url)?;
    let bytes: [u8; 32] = raw.try_into().map_err(|_| KeyError::InvalidLength)?;
    VerifyingKey::from_bytes(&bytes).map_err(|_| KeyError::InvalidPublicKey)
}

/// Checks whether `value` is a 64-character lowercase hexadecimal SHA-256 fingerprint.
pub fn is_device_fingerprint(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Formats UTC timestamps identically to JS `Date.prototype.toISOString()` (`YYYY-MM-DDTHH:MM:SS.sssZ`).
pub fn format_iso_millis(dt: DateTime<Utc>) -> String {
    dt.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// Strict `YYYY-MM-DD` UTC calendar date check matching `scripts/license.ts`.
fn parse_utc_day(value: &str) -> Option<NaiveDate> {
    let bytes = value.as_bytes();
    if bytes.len() != 10
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !bytes
            .iter()
            .enumerate()
            .all(|(i, b)| i == 4 || i == 7 || b.is_ascii_digit())
    {
        return None;
    }
    NaiveDate::parse_from_str(value, "%Y-%m-%d").ok()
}

/// Strict RFC 3339 timestamp parser matching `scripts/license.ts`:
/// `YYYY-MM-DDTHH:MM:SS(.frac)?(Z|±HH:MM)` with valid calendar date and uppercase `T`/`Z`.
pub fn parse_rfc3339_strict(value: &str) -> Option<DateTime<Utc>> {
    let bytes = value.as_bytes();
    if bytes.len() < 20 || bytes[10] != b'T' {
        return None;
    }
    parse_utc_day(&value[..10])?;

    // Validate time portion HH:MM:SS (hours 00-23, minutes 00-59, seconds 00-59).
    if bytes[13] != b':' || bytes[16] != b':' {
        return None;
    }
    let hh: u8 = value[11..13].parse().ok()?;
    let mm: u8 = value[14..16].parse().ok()?;
    let ss: u8 = value[17..19].parse().ok()?;
    if hh > 23 || mm > 59 || ss > 59 {
        return None;
    }

    let mut idx = 19;
    if bytes.get(idx) == Some(&b'.') {
        idx += 1;
        let frac_start = idx;
        while bytes.get(idx).is_some_and(u8::is_ascii_digit) {
            idx += 1;
        }
        if idx == frac_start {
            return None;
        }
    }

    // Validate timezone suffix: `Z` or `±HH:MM` (uppercase `Z` only).
    let tz = &value[idx..];
    if tz == "Z" {
        // ok
    } else {
        let tz_bytes = tz.as_bytes();
        if tz_bytes.len() != 6
            || (tz_bytes[0] != b'+' && tz_bytes[0] != b'-')
            || tz_bytes[3] != b':'
            || !tz_bytes[1].is_ascii_digit()
            || !tz_bytes[2].is_ascii_digit()
            || !tz_bytes[4].is_ascii_digit()
            || !tz_bytes[5].is_ascii_digit()
        {
            return None;
        }
        let tz_hh: u8 = tz[1..3].parse().ok()?;
        let tz_mm: u8 = tz[4..6].parse().ok()?;
        if tz_hh > 23 || tz_mm > 59 {
            return None;
        }
    }

    DateTime::parse_from_rfc3339(value).ok().map(|dt| dt.with_timezone(&Utc))
}

fn max_expiry_utc() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(9999, 12, 31, 23, 59, 59)
        .single()
        .expect("valid max UTC datetime")
        + Duration::milliseconds(999)
}

/// Resolves expiry from either positive `days` or `until` (`YYYY-MM-DD`, UTC end-of-day = next day `00:00:00.000Z`).
pub fn resolve_expiry(
    days: Option<i64>,
    until: Option<&str>,
    now: DateTime<Utc>,
) -> Result<DateTime<Utc>, IssueError> {
    let max_expiry = max_expiry_utc();
    match (days, until.map(str::trim).filter(|s| !s.is_empty())) {
        (Some(_), Some(_)) => Err(IssueError::AmbiguousExpiry),
        (None, None) => Err(IssueError::MissingExpiry),
        (Some(d), None) => {
            if d <= 0 {
                return Err(IssueError::InvalidDays);
            }
            let delta = Duration::try_days(d).ok_or(IssueError::ExpiryOutOfRange)?;
            let expiry = now.checked_add_signed(delta).ok_or(IssueError::ExpiryOutOfRange)?;
            if expiry <= now || expiry > max_expiry {
                return Err(IssueError::ExpiryOutOfRange);
            }
            Ok(expiry)
        }
        (None, Some(date_str)) => {
            let date = parse_utc_day(date_str).ok_or(IssueError::InvalidUntilDate)?;
            let next_day = date.succ_opt().ok_or(IssueError::ExpiryOutOfRange)?;
            let dt = Utc.from_utc_datetime(&next_day.and_hms_opt(0, 0, 0).expect("valid midnight"));
            if dt > max_expiry {
                return Err(IssueError::ExpiryOutOfRange);
            }
            if dt <= now {
                return Err(IssueError::ExpiryNotInFuture);
            }
            Ok(dt)
        }
    }
}

/// Serializes a [`LicensePayload`] into canonical compact UTF-8 JSON bytes.
pub fn canonical_payload_bytes(payload: &LicensePayload) -> Result<Vec<u8>, IssueError> {
    serde_json::to_vec(payload).map_err(|e| IssueError::Serialize(e.to_string()))
}

/// Signs an already-constructed [`LicensePayload`] into `<base64url(json)>.<base64url(sig)>`.
pub fn sign_payload(signing_key: &SigningKey, payload: &LicensePayload) -> Result<String, IssueError> {
    let bytes = canonical_payload_bytes(payload)?;
    let sig = signing_key.sign(&bytes);
    let token = format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(&bytes),
        URL_SAFE_NO_PAD.encode(sig.to_bytes())
    );
    if token.len() > MAX_LICENSE_BYTES {
        return Err(IssueError::TokenTooLarge);
    }
    Ok(token)
}

/// Validates issuance inputs, builds the canonical [`LicensePayload`], and signs it with `signing_key`.
pub fn issue_license(
    signing_key: &SigningKey,
    expected_public_key: Option<&str>,
    options: IssueOptions<'_>,
    now: DateTime<Utc>,
) -> Result<(String, LicensePayload), IssueError> {
    let product = options.product.trim();
    if product.is_empty() {
        return Err(IssueError::MissingProduct);
    }
    let licensee = options.licensee.trim();
    if licensee.is_empty() {
        return Err(IssueError::MissingLicensee);
    }
    let normalized_device = match options.device.map(str::trim).filter(|s| !s.is_empty()) {
        Some(d) => {
            if !is_device_fingerprint(d) {
                return Err(IssueError::InvalidDeviceFingerprint);
            }
            Some(d.to_string())
        }
        None => None,
    };

    if let Some(expected) = expected_public_key {
        let actual = public_key_base64url(signing_key);
        let expected_trimmed = expected.trim();
        if actual != expected_trimmed {
            return Err(IssueError::PublicKeyMismatch {
                actual,
                expected: expected_trimmed.to_string(),
            });
        }
    }

    let expires = resolve_expiry(options.days, options.until, now)?;
    let payload = LicensePayload {
        v: LICENSE_VERSION,
        product: product.to_string(),
        licensee: licensee.to_string(),
        issued_at: format_iso_millis(now),
        expires_at: format_iso_millis(expires),
        device: normalized_device,
    };

    let token = sign_payload(signing_key, &payload)?;
    Ok((token, payload))
}

/// Best-effort unverified payload decode for diagnostic inspection (never trust without [`verify_license`]).
pub fn decode_payload_unverified(token: &str) -> Option<LicensePayload> {
    let token = token.trim();
    if token.is_empty() || token.len() > MAX_LICENSE_BYTES {
        return None;
    }
    let mut parts = token.split('.');
    let (Some(payload_b64), Some(sig_b64), None) = (parts.next(), parts.next(), parts.next()) else {
        return None;
    };
    if payload_b64.is_empty() || sig_b64.is_empty() {
        return None;
    }
    let bytes = URL_SAFE_NO_PAD.decode(payload_b64.as_bytes()).ok()?;
    serde_json::from_slice::<LicensePayload>(&bytes).ok()
}

/// Verifies a `.twlic` token against an unpadded base64url Ed25519 public key.
///
/// Checks in order:
/// 1. Non-empty and `<= 8192` bytes (after trimming whitespace).
/// 2. Valid Ed25519 public key.
/// 3. Exact 2-part `<base64url(payload)>.<base64url(sig)>` structure (strict unpadded base64url).
/// 4. Strict Ed25519 signature verification (`verify_strict`).
/// 5. UTF-8 JSON deserialization and schema validation (`v == 1`, non-empty product/licensee, valid optional device).
/// 6. Expected product match (if configured in `options.expected_product`).
/// 7. Strict RFC 3339 timestamps, `issued <= now`, `expires > issued`, and `expires > now`.
/// 8. Optional device binding per `options.device_check`.
pub fn verify_license(
    token: &str,
    public_key_b64url: &str,
    now: DateTime<Utc>,
    options: VerifyOptions<'_>,
) -> Result<LicensePayload, LicenseError> {
    let token = token.trim();
    if token.is_empty() {
        return Err(LicenseError::Empty);
    }
    if token.len() > MAX_LICENSE_BYTES {
        return Err(LicenseError::TooLarge);
    }

    let verifying_key = parse_public_key_base64url(public_key_b64url).map_err(|_| LicenseError::Unconfigured)?;

    let mut parts = token.split('.');
    let (Some(payload_b64), Some(sig_b64), None) = (parts.next(), parts.next(), parts.next()) else {
        return Err(LicenseError::Format);
    };
    if payload_b64.is_empty() || sig_b64.is_empty() {
        return Err(LicenseError::Format);
    }

    let payload_bytes = URL_SAFE_NO_PAD
        .decode(payload_b64.as_bytes())
        .map_err(|_| LicenseError::Format)?;
    let sig_bytes = URL_SAFE_NO_PAD
        .decode(sig_b64.as_bytes())
        .map_err(|_| LicenseError::Format)?;

    let signature = Signature::try_from(sig_bytes.as_slice()).map_err(|_| LicenseError::Signature)?;
    verifying_key
        .verify_strict(&payload_bytes, &signature)
        .map_err(|_| LicenseError::Signature)?;

    let payload: LicensePayload = serde_json::from_slice(&payload_bytes).map_err(|_| LicenseError::Content)?;
    if payload.v != LICENSE_VERSION
        || payload.product.trim().is_empty()
        || payload.licensee.trim().is_empty()
        || payload.device.as_deref().is_some_and(|d| !is_device_fingerprint(d))
    {
        return Err(LicenseError::Content);
    }

    if let Some(expected_prod) = options
        .expected_product
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && payload.product != expected_prod
    {
        return Err(LicenseError::WrongProduct {
            actual: payload.product,
            expected: expected_prod.to_string(),
        });
    }

    let issued = parse_rfc3339_strict(&payload.issued_at).ok_or(LicenseError::Period)?;
    let expires = parse_rfc3339_strict(&payload.expires_at).ok_or(LicenseError::Period)?;
    if issued > now || expires <= issued {
        return Err(LicenseError::Period);
    }
    if expires <= now {
        return Err(LicenseError::Expired {
            expires_at: payload.expires_at,
        });
    }

    if let Some(bound) = &payload.device {
        match options.device_check {
            DeviceCheck::Strict(actual) => {
                if actual.map(str::trim).filter(|s| !s.is_empty()) != Some(bound.as_str()) {
                    return Err(LicenseError::DeviceMismatch);
                }
            }
            DeviceCheck::IfProvided(actual) => {
                if let Some(actual) = actual.map(str::trim).filter(|s| !s.is_empty())
                    && actual != bound
                {
                    return Err(LicenseError::DeviceMismatch);
                }
            }
            DeviceCheck::Skip => {}
        }
    }

    Ok(payload)
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn strict_rfc3339_rejects_lowercase_space_and_impossible_dates() {
        assert!(parse_rfc3339_strict("2026-11-30T13:00:00Z").is_some());
        assert!(parse_rfc3339_strict("2026-11-30T13:00:00.000Z").is_some());
        assert!(parse_rfc3339_strict("2026-11-30T21:00:00+08:00").is_some());
        assert!(parse_rfc3339_strict("2027-02-30T00:00:00Z").is_none());
        assert!(parse_rfc3339_strict("2026-11-30 13:00:00Z").is_none());
        assert!(parse_rfc3339_strict("2026-11-30t13:00:00z").is_none());
        assert!(parse_rfc3339_strict("2026-5-1T00:00:00Z").is_none());
    }

    #[test]
    fn resolve_expiry_handles_days_until_and_bounds() {
        let now = Utc.with_ymd_and_hms(2026, 5, 1, 10, 0, 0).unwrap();
        let exp_days = resolve_expiry(Some(30), None, now).unwrap();
        assert_eq!(format_iso_millis(exp_days), "2026-05-31T10:00:00.000Z");

        let exp_until = resolve_expiry(None, Some("2026-12-31"), now).unwrap();
        assert_eq!(format_iso_millis(exp_until), "2027-01-01T00:00:00.000Z");

        assert_eq!(resolve_expiry(Some(1), Some("2026-12-31"), now), Err(IssueError::AmbiguousExpiry));
        assert_eq!(resolve_expiry(None, None, now), Err(IssueError::MissingExpiry));
        assert_eq!(resolve_expiry(Some(0), None, now), Err(IssueError::InvalidDays));
        assert_eq!(resolve_expiry(Some(-5), None, now), Err(IssueError::InvalidDays));
        assert_eq!(resolve_expiry(None, Some("2027-02-30"), now), Err(IssueError::InvalidUntilDate));
        assert_eq!(resolve_expiry(None, Some("2026-5-2"), now), Err(IssueError::InvalidUntilDate));
        assert_eq!(resolve_expiry(None, Some("2026-04-30"), now), Err(IssueError::ExpiryNotInFuture));
        assert_eq!(resolve_expiry(None, Some("9999-12-31"), now), Err(IssueError::ExpiryOutOfRange));
    }

    #[test]
    fn rejects_empty_and_oversized_tokens() {
        let sk = SigningKey::from_bytes(&[7u8; 32]);
        let pk = public_key_base64url(&sk);
        let now = Utc.with_ymd_and_hms(2026, 5, 1, 12, 0, 0).unwrap();
        let opts = VerifyOptions::strict(DEFAULT_PRODUCT, None);

        assert_eq!(verify_license("", &pk, now, opts), Err(LicenseError::Empty));
        assert_eq!(verify_license("   \n\t ", &pk, now, opts), Err(LicenseError::Empty));
        assert_eq!(
            verify_license(&"a".repeat(MAX_LICENSE_BYTES + 1), &pk, now, opts),
            Err(LicenseError::TooLarge)
        );
        assert_eq!(verify_license(".", &pk, now, opts), Err(LicenseError::Format));
        assert_eq!(verify_license("abc.", &pk, now, opts), Err(LicenseError::Format));
        assert_eq!(verify_license(".abc", &pk, now, opts), Err(LicenseError::Format));
    }
}
