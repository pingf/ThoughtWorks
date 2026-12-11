//! macOS code-signing preflight and certificate-chain repair.
//!
//! `codesign` fails with `errSecInternalComponent` / "unable to build chain to self-signed
//! root" when the Apple intermediate CA that issued the signing certificate is missing from
//! the keychain, or when the leaf certificate was manually marked "Always Trust". Both are
//! detected here before a multi-minute release build starts.

use serde::Serialize;
use std::path::PathBuf;
use std::process::Command;

/// Apple intermediates published at the AIA URLs embedded in Apple-issued certificates.
/// `certs.apple.com` serves DER directly and is not blocked like apple.com/certificateauthority.
const APPLE_INTERMEDIATES: &[(&str, &str)] = &[
    ("Apple WWDR CA G3", "http://certs.apple.com/wwdrg3.der"),
    ("Developer ID CA G2", "http://certs.apple.com/devidg2.der"),
];

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SigningPreflight {
    pub identity: String,
    pub ok: bool,
    /// "ok" | "chain" | "trust-override" | "no-identity" | "locked" | "other"
    pub problem: String,
    pub message: String,
    pub detail: Option<String>,
}

fn login_keychain() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join("Library/Keychains/login.keychain-db"))
}

/// Certificates whose trust was overridden by the user (e.g. "Always Trust" on a leaf).
fn trust_overridden_names() -> Vec<String> {
    let Ok(out) = Command::new("security").arg("dump-trust-settings").output() else {
        return Vec::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.trim().strip_prefix("Cert ").and_then(|r| r.split_once(": ")))
        .map(|(_, name)| name.trim().to_string())
        .collect()
}

/// Signs a throwaway copy of `/usr/bin/true` with the same flags Tauri uses.
pub fn preflight(identity: &str) -> SigningPreflight {
    let identity = identity.trim().to_string();
    let fail = |problem: &str, message: String, detail: Option<String>| SigningPreflight {
        identity: identity.clone(),
        ok: false,
        problem: problem.into(),
        message,
        detail,
    };
    if !cfg!(target_os = "macos") || identity.is_empty() {
        return SigningPreflight {
            identity: identity.clone(),
            ok: true,
            problem: "ok".into(),
            message: "Ad-hoc 签名，无需证书".into(),
            detail: None,
        };
    }

    let probe = std::env::temp_dir().join(format!("tw-sign-probe-{}", std::process::id()));
    if let Err(e) = std::fs::copy("/usr/bin/true", &probe) {
        return fail("other", format!("无法创建签名探针文件：{e}"), None);
    }
    let out = Command::new("codesign")
        .args(["--force", "--options", "runtime", "--timestamp", "-s"])
        .arg(&identity)
        .arg(&probe)
        .output();
    let _ = std::fs::remove_file(&probe);
    let out = match out {
        Ok(o) => o,
        Err(e) => return fail("other", format!("无法运行 codesign：{e}"), None),
    };
    if out.status.success() {
        return SigningPreflight {
            identity: identity.clone(),
            ok: true,
            problem: "ok".into(),
            message: "证书可正常签名".into(),
            detail: None,
        };
    }

    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    let overridden = trust_overridden_names()
        .into_iter()
        .any(|n| identity.contains(&n) || n.contains(&identity));
    if stderr.contains("no identity found") {
        fail(
            "no-identity",
            "钥匙串中找不到该证书，或证书没有对应的私钥（需用本机生成的 CSR 申请）".into(),
            Some(stderr),
        )
    } else if stderr.contains("unable to build chain") || stderr.contains("errSecInternalComponent") {
        if overridden {
            fail(
                "trust-override",
                "证书被手动设为「始终信任」，导致证书链校验失败。请在钥匙串访问中把该证书的信任改回「使用系统默认」".into(),
                Some(stderr),
            )
        } else {
            fail(
                "chain",
                "缺少 Apple 中间证书（WWDR G3），证书链不完整。点击「修复证书链」自动安装".into(),
                Some(stderr),
            )
        }
    } else if stderr.contains("User interaction is not allowed") {
        fail("locked", "钥匙串已锁定，请先解锁登录钥匙串".into(), Some(stderr))
    } else {
        fail("other", "codesign 签名测试失败".into(), Some(stderr))
    }
}

/// Downloads the Apple intermediates and imports them into the login keychain.
/// Intermediates are not trust anchors, so no trust settings change.
pub fn install_apple_intermediates() -> Result<Vec<String>, String> {
    if !cfg!(target_os = "macos") {
        return Err("仅 macOS 需要安装 Apple 中间证书".into());
    }
    let keychain = login_keychain().ok_or("无法定位登录钥匙串")?;
    let dir = std::env::temp_dir();
    let mut log = Vec::new();
    let proxy_cfg = crate::workspace::load_config().proxy;
    let proxy_url = if proxy_cfg.enabled {
        proxy_cfg
            .url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    } else {
        None
    };
    for (label, url) in APPLE_INTERMEDIATES {
        let file = dir.join(url.rsplit('/').next().unwrap_or("apple-ca.der"));
        let mut dl_cmd = Command::new("curl");
        dl_cmd.args(["-fsSL", "--max-time", "30"]);
        if let Some(ref p) = proxy_url {
            dl_cmd.args(["--proxy", p]);
        }
        let dl = dl_cmd
            .arg("-o")
            .arg(&file)
            .arg(url)
            .output()
            .map_err(|e| format!("无法运行 curl：{e}"))?;
        if !dl.status.success() {
            return Err(format!(
                "下载 {label} 失败：{}",
                String::from_utf8_lossy(&dl.stderr).trim()
            ));
        }
        let imp = Command::new("security")
            .arg("import")
            .arg(&file)
            .arg("-k")
            .arg(&keychain)
            .output()
            .map_err(|e| format!("无法运行 security：{e}"))?;
        let _ = std::fs::remove_file(&file);
        let msg = format!(
            "{}{}",
            String::from_utf8_lossy(&imp.stdout).trim(),
            String::from_utf8_lossy(&imp.stderr).trim()
        );
        if imp.status.success() {
            log.push(format!("{label}：已安装"));
        } else if msg.contains("already exists") {
            log.push(format!("{label}：已存在"));
        } else {
            return Err(format!("导入 {label} 失败：{msg}"));
        }
    }
    Ok(log)
}
