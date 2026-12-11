use chrono::{DateTime, Utc};
use serde::Deserialize;
use std::collections::HashMap;
use tw_license::{
    IssueOptions, LicenseError, LicensePayload, SigningKey, VerifyOptions, canonical_payload_bytes,
    decode_pkcs8_pem, encode_pkcs8_pem, issue_license, parse_public_key_base64url,
    public_key_base64url, verify_license,
};

const VECTORS_JSON: &str = include_str!("../test-vectors.json");

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct VectorFile {
    schema_version: u32,
    default_product: String,
    keys: HashMap<String, KeyVector>,
    issue_vectors: Vec<IssueVector>,
    verify_vectors: Vec<VerifyVector>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct KeyVector {
    seed_hex: String,
    pkcs8_pem: String,
    public_key_base64_url: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IssueVector {
    name: String,
    product: String,
    licensee: String,
    days: Option<i64>,
    until: Option<String>,
    device: Option<String>,
    now: String,
    canonical_payload_json: String,
    expected_payload: LicensePayload,
    expected_token: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct VerifyVector {
    name: String,
    token: String,
    public_key: String,
    now: String,
    device: Option<String>,
    expected: String,
    expected_strict: String,
    expected_licensee: Option<String>,
}

fn decode_hex_32(hex: &str) -> [u8; 32] {
    assert_eq!(hex.len(), 64, "seedHex must be 64 hex chars");
    let mut out = [0u8; 32];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).expect("valid hex");
    }
    out
}

fn parse_utc(ts: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(ts).expect("valid RFC3339").with_timezone(&Utc)
}

fn error_code(err: &LicenseError) -> &'static str {
    match err {
        LicenseError::Missing => "missing",
        LicenseError::Empty => "empty",
        LicenseError::Unconfigured => "unconfigured",
        LicenseError::TooLarge => "too_large",
        LicenseError::Format => "format",
        LicenseError::Signature => "signature",
        LicenseError::Content => "content",
        LicenseError::WrongProduct { .. } => "wrong_product",
        LicenseError::Period => "period",
        LicenseError::Expired { .. } => "expired",
        LicenseError::DeviceMismatch => "device_mismatch",
    }
}

#[test]
fn shared_keys_match_pkcs8_pem_and_base64url_public_key() {
    let file: VectorFile = serde_json::from_str(VECTORS_JSON).expect("parse test-vectors.json");
    assert_eq!(file.schema_version, 1);
    assert_eq!(file.default_product, tw_license::DEFAULT_PRODUCT);

    for (name, kv) in &file.keys {
        let seed = decode_hex_32(&kv.seed_hex);
        let pem = encode_pkcs8_pem(&seed);
        assert_eq!(pem, kv.pkcs8_pem, "key {name}: PEM mismatch");

        let decoded = decode_pkcs8_pem(&kv.pkcs8_pem).expect("decode pem");
        assert_eq!(decoded.to_bytes(), seed, "key {name}: decoded seed mismatch");

        let sk = SigningKey::from_bytes(&seed);
        let pub_b64 = public_key_base64url(&sk);
        assert_eq!(pub_b64, kv.public_key_base64_url, "key {name}: public key mismatch");

        let vk = parse_public_key_base64url(&pub_b64).expect("parse pubkey");
        assert_eq!(vk.as_bytes(), sk.verifying_key().as_bytes());
    }
}

#[test]
fn shared_issue_vectors_match_byte_for_byte() {
    let file: VectorFile = serde_json::from_str(VECTORS_JSON).expect("parse test-vectors.json");
    let primary = &file.keys["primary"];
    let sk = decode_pkcs8_pem(&primary.pkcs8_pem).expect("decode primary key");

    assert!(!file.issue_vectors.is_empty());
    for vec in &file.issue_vectors {
        let (token, payload) = issue_license(
            &sk,
            Some(&primary.public_key_base64_url),
            IssueOptions {
                product: &vec.product,
                licensee: &vec.licensee,
                days: vec.days,
                until: vec.until.as_deref(),
                device: vec.device.as_deref(),
            },
            parse_utc(&vec.now),
        )
        .unwrap_or_else(|e| panic!("issue vector '{}' failed: {e}", vec.name));

        assert_eq!(payload, vec.expected_payload, "vector '{}': payload mismatch", vec.name);

        let canonical_json = String::from_utf8(canonical_payload_bytes(&payload).unwrap()).unwrap();
        assert_eq!(
            canonical_json, vec.canonical_payload_json,
            "vector '{}': canonical JSON mismatch",
            vec.name
        );

        assert_eq!(
            token, vec.expected_token,
            "vector '{}': signed token mismatch (must be byte-for-byte identical to scripts/license.ts)",
            vec.name
        );
    }
}

#[test]
fn shared_verify_vectors_match_inspect_and_strict_modes() {
    let file: VectorFile = serde_json::from_str(VECTORS_JSON).expect("parse test-vectors.json");
    assert!(!file.verify_vectors.is_empty());

    for vec in &file.verify_vectors {
        let pub_b64 = &file.keys[&vec.public_key].public_key_base64_url;
        let now = parse_utc(&vec.now);

        // 1. Inspect / IfProvided mode (matches scripts/license.ts and Pro Studio)
        let inspect_res = verify_license(
            &vec.token,
            pub_b64,
            now,
            VerifyOptions::inspect(Some(&file.default_product), vec.device.as_deref()),
        );
        if vec.expected == "valid" {
            let payload = inspect_res
                .unwrap_or_else(|e| panic!("vector '{}' expected valid in inspect mode, got {e:?}", vec.name));
            if let Some(expected_licensee) = &vec.expected_licensee {
                assert_eq!(&payload.licensee, expected_licensee, "vector '{}'", vec.name);
            }
        } else {
            let err = inspect_res.expect_err(&format!(
                "vector '{}' expected '{}' in inspect mode, got Ok",
                vec.name, vec.expected
            ));
            assert_eq!(
                error_code(&err),
                vec.expected,
                "vector '{}' inspect error mismatch: {err:?}",
                vec.name
            );
        }

        // 2. Strict mode (matches tw-browser-agent runtime enforcement)
        let strict_res = verify_license(
            &vec.token,
            pub_b64,
            now,
            VerifyOptions::strict(&file.default_product, vec.device.as_deref()),
        );
        if vec.expected_strict == "valid" {
            let payload = strict_res
                .unwrap_or_else(|e| panic!("vector '{}' expected valid in strict mode, got {e:?}", vec.name));
            if let Some(expected_licensee) = &vec.expected_licensee {
                assert_eq!(&payload.licensee, expected_licensee, "vector '{}'", vec.name);
            }
        } else {
            let err = strict_res.expect_err(&format!(
                "vector '{}' expected '{}' in strict mode, got Ok",
                vec.name, vec.expected_strict
            ));
            assert_eq!(
                error_code(&err),
                vec.expected_strict,
                "vector '{}' strict error mismatch: {err:?}",
                vec.name
            );
        }
    }
}
