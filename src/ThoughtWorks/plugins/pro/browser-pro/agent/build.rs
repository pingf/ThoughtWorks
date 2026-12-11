//! Embeds the license public key: `TW_LICENSE_PUBKEY` wins over `../license.pub`.
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-env-changed=TW_LICENSE_PUBKEY");
    let file = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("manifest dir")).join("..").join("license.pub");
    println!("cargo:rerun-if-changed={}", file.display());

    let key = match std::env::var("TW_LICENSE_PUBKEY") {
        Ok(value) if !value.trim().is_empty() => value,
        _ => std::fs::read_to_string(&file).unwrap_or_else(|_| "UNCONFIGURED".into()),
    };
    let key = key.trim();
    if key != "UNCONFIGURED" && !valid_key(key) {
        panic!("license public key must be 32 bytes in unpadded base64url, or UNCONFIGURED");
    }
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("out dir")).join("license.pub");
    std::fs::write(out, key).expect("write license.pub");
}

fn valid_key(key: &str) -> bool {
    key.len() == 43 && key.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}
