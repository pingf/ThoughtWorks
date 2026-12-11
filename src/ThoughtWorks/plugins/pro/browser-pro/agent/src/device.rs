//! Device fingerprint for licenses bound with `--device`:
//! `sha256_hex("thoughtworks.browser-pro/device/v1\n" + machine id)`.
use sha2::{Digest, Sha256};
use std::sync::OnceLock;

const DOMAIN: &str = "thoughtworks.browser-pro/device/v1\n";

/// The cached fingerprint of this machine, or `None` when no stable id exists.
pub fn fingerprint() -> Option<&'static str> {
    static CACHE: OnceLock<Option<String>> = OnceLock::new();
    CACHE.get_or_init(|| machine_id().map(|id| fingerprint_of(&id))).as_deref()
}

pub fn fingerprint_of(machine_id: &str) -> String {
    hex(&Sha256::digest(format!("{DOMAIN}{}", machine_id.trim().to_lowercase())))
}

pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::with_capacity(bytes.len() * 2), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}

#[cfg(target_os = "macos")]
fn machine_id() -> Option<String> {
    let output =
        std::process::Command::new("/usr/sbin/ioreg").args(["-rd1", "-c", "IOPlatformExpertDevice"]).output().ok()?;
    parse_ioreg(&String::from_utf8_lossy(&output.stdout))
}

#[cfg(any(target_os = "macos", test))]
fn parse_ioreg(text: &str) -> Option<String> {
    let line = text.lines().find(|line| line.contains("\"IOPlatformUUID\""))?;
    let value = line.split('=').nth(1)?.trim().trim_matches('"');
    (!value.is_empty()).then(|| value.to_owned())
}

#[cfg(all(unix, not(target_os = "macos")))]
fn machine_id() -> Option<String> {
    ["/etc/machine-id", "/var/lib/dbus/machine-id"]
        .iter()
        .find_map(|path| std::fs::read_to_string(path).ok())
        .map(|id| id.trim().to_owned())
        .filter(|id| !id.is_empty())
}

#[cfg(windows)]
fn machine_id() -> Option<String> {
    let output = std::process::Command::new("reg")
        .args(["query", r"HKLM\SOFTWARE\Microsoft\Cryptography", "/v", "MachineGuid"])
        .output()
        .ok()?;
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .find(|line| line.contains("MachineGuid"))
        .and_then(|line| line.split_whitespace().last())
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_is_lowercase_sha256_hex() {
        let value = fingerprint_of("ABC-123");
        assert!(crate::license::is_fingerprint(&value));
        assert_eq!(value, fingerprint_of(" abc-123\n"));
        assert_ne!(value, fingerprint_of("abc-124"));
    }

    #[test]
    fn parses_ioreg_output() {
        let text = "  | {\n    \"IOPlatformSerialNumber\" = \"X\"\n    \"IOPlatformUUID\" = \"1234-ABCD\"\n";
        assert_eq!(parse_ioreg(text).as_deref(), Some("1234-ABCD"));
        assert_eq!(parse_ioreg("nothing"), None);
    }
}
