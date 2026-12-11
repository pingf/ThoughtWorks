//! Chrome for Testing download (plan §2, D3).
//!
//! CfT publishes no SHA-256, so integrity comes from the bucket's `x-goog-hash`
//! MD5 (and the exact `Content-Length`) or from a pinned
//! `TW_BROWSER_PRO_CHROME_SHA256`. The SHA-256 of the archive and of the
//! extracted executable are recorded in `install.json`; the executable is
//! re-hashed before every launch.
use crate::device::hex;
use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use futures_util::StreamExt;
use md5::Md5;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

pub const VERSIONS_URL: &str =
    "https://googlechromelabs.github.io/chrome-for-testing/last-known-good-versions-with-downloads.json";
const MANIFEST: &str = "install.json";
const PIN_ENV: &str = "TW_BROWSER_PRO_CHROME_SHA256";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Install {
    pub version: String,
    pub platform: String,
    pub zip_sha256: String,
    /// Relative to the install directory.
    pub executable: String,
    pub executable_sha256: String,
}

/// CfT platform key for this build target.
pub fn platform() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Some("mac-arm64"),
        ("macos", "x86_64") => Some("mac-x64"),
        ("linux", "x86_64") => Some("linux64"),
        ("windows", "x86_64") => Some("win64"),
        ("windows", "x86") => Some("win32"),
        _ => None,
    }
}

pub fn executable_in_zip(platform: &str) -> String {
    match platform {
        "mac-arm64" | "mac-x64" => {
            format!("chrome-{platform}/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing")
        }
        "win64" | "win32" => format!("chrome-{platform}/chrome.exe"),
        _ => format!("chrome-{platform}/chrome"),
    }
}

/// Picks `(version, url)` of the Stable download for `platform`.
pub fn stable_download(versions: &Value, platform: &str) -> Result<(String, String)> {
    let stable = &versions["channels"]["Stable"];
    let version = stable["version"].as_str().context("CfT: missing Stable version")?;
    if !version.split('.').all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())) {
        bail!("CfT: unexpected version {version:?}");
    }
    let url = stable["downloads"]["chrome"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|item| item["platform"] == platform)
        .and_then(|item| item["url"].as_str())
        .with_context(|| format!("CfT: no Stable download for {platform}"))?;
    if !url.starts_with("https://") {
        bail!("CfT: download URL must use HTTPS");
    }
    Ok((version.to_owned(), url.to_owned()))
}

/// MD5 from `x-goog-hash: crc32c=…, md5=…` (possibly repeated headers).
pub fn goog_md5<'a>(values: impl IntoIterator<Item = &'a str>) -> Option<Vec<u8>> {
    values
        .into_iter()
        .flat_map(|value| value.split(','))
        .find_map(|part| part.trim().strip_prefix("md5="))
        .and_then(|b64| STANDARD.decode(b64).ok())
        .filter(|md5| md5.len() == 16)
}

pub fn sha256_file(path: &Path) -> Result<String> {
    let mut file = std::fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 1 << 16];
    loop {
        let n = std::io::Read::read(&mut file, &mut buffer)?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
    }
    Ok(hex(&hasher.finalize()))
}

/// Returns a verified existing install under `root` (`$DATA/chrome`), newest first.
pub fn find_installed(root: &Path) -> Option<(PathBuf, Install)> {
    let mut installs: Vec<(Vec<u64>, PathBuf, Install)> = std::fs::read_dir(root)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let dir = entry.path();
            let text = std::fs::read_to_string(dir.join(MANIFEST)).ok()?;
            let install: Install = serde_json::from_str(&text).ok()?;
            let version = install.version.split('.').map(|p| p.parse().unwrap_or(0)).collect();
            Some((version, dir, install))
        })
        .collect();
    installs.sort_by(|a, b| b.0.cmp(&a.0));
    installs.into_iter().find_map(|(_, dir, install)| {
        let exe = dir.join(&install.executable);
        match sha256_file(&exe) {
            Ok(hash) if hash == install.executable_sha256 => Some((exe, install)),
            Ok(_) => {
                eprintln!("chrome: {} does not match its recorded SHA-256; ignoring", exe.display());
                None
            }
            Err(_) => None,
        }
    })
}

/// Progress callback payloads match the panel's `{type:"download", stage, received?, total?, error?}`.
pub type Progress<'a> = &'a (dyn Fn(Value) + Send + Sync);

/// Downloads, verifies and installs the current Stable build under `root`.
pub async fn install(root: &Path, progress: Progress<'_>) -> Result<PathBuf> {
    let platform = platform().ok_or_else(|| anyhow!("bundled Chrome is not available for this platform"))?;
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(20))
        .user_agent(concat!("tw-browser-agent/", env!("CARGO_PKG_VERSION")))
        .build()?;
    progress(json!({"type": "download", "stage": "download", "received": 0}));
    let versions: Value =
        client.get(VERSIONS_URL).timeout(Duration::from_secs(30)).send().await?.error_for_status()?.json().await?;
    let (version, url) = stable_download(&versions, platform)?;
    let target = root.join(&version);
    if let Some((exe, _)) = find_installed(root).filter(|(_, i)| i.version == version) {
        return Ok(exe);
    }

    std::fs::create_dir_all(root)?;
    let part = root.join(format!(".download-{version}.zip.part"));
    let response = client.get(&url).send().await?.error_for_status()?;
    let total = response.content_length();
    let md5 = goog_md5(response.headers().get_all("x-goog-hash").iter().filter_map(|v| v.to_str().ok()));
    let pinned = std::env::var(PIN_ENV).ok().map(|v| v.trim().to_lowercase()).filter(|v| !v.is_empty());
    if md5.is_none() && pinned.is_none() {
        bail!("the Chrome download has no published checksum; set {PIN_ENV} to install it");
    }

    let mut file = std::fs::File::create(&part)?;
    let (mut sha, mut md) = (Sha256::new(), Md5::new());
    let mut received = 0u64;
    let mut last = Instant::now();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        file.write_all(&chunk)?;
        sha.update(&chunk);
        md.update(&chunk);
        received += chunk.len() as u64;
        if last.elapsed() >= Duration::from_millis(250) {
            last = Instant::now();
            progress(json!({"type": "download", "stage": "download", "received": received, "total": total}));
        }
    }
    file.sync_all()?;
    drop(file);

    progress(json!({"type": "download", "stage": "verify", "received": received, "total": total}));
    let zip_sha256 = hex(&sha.finalize());
    let verified = (|| {
        if total.is_some_and(|total| total != received) {
            bail!("the Chrome download is incomplete ({received} of {} bytes)", total.unwrap_or(0));
        }
        if let Some(expected) = &md5
            && md.finalize().as_slice() != expected.as_slice()
        {
            bail!("the Chrome download failed its MD5 check");
        }
        if let Some(pinned) = &pinned
            && *pinned != zip_sha256
        {
            bail!("the Chrome download does not match {PIN_ENV}");
        }
        Ok(())
    })();
    if let Err(error) = verified {
        let _ = std::fs::remove_file(&part);
        return Err(error);
    }

    progress(json!({"type": "download", "stage": "extract"}));
    let staging = root.join(format!(".staging-{version}"));
    let _ = std::fs::remove_dir_all(&staging);
    let (extract_part, extract_dir) = (part.clone(), staging.clone());
    let result = tokio::task::spawn_blocking(move || extract(&extract_part, &extract_dir))
        .await
        .map_err(|e| anyhow!(e.to_string()))?;
    let _ = std::fs::remove_file(&part);
    if let Err(error) = result {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(error);
    }

    let executable = executable_in_zip(platform);
    let exe = staging.join(&executable);
    let install = Install {
        version: version.clone(),
        platform: platform.to_owned(),
        zip_sha256,
        executable_sha256: sha256_file(&exe).context("the Chrome archive has no executable")?,
        executable: executable.clone(),
    };
    std::fs::write(staging.join(MANIFEST), serde_json::to_vec_pretty(&install)?)?;
    let _ = std::fs::remove_dir_all(&target);
    std::fs::rename(&staging, &target)?;
    progress(json!({"type": "download", "stage": "done"}));
    Ok(target.join(executable))
}

/// Extracts `zip` into `dest`, rejecting entries or symlinks that escape it.
pub fn extract(zip: &Path, dest: &Path) -> Result<()> {
    let mut archive = zip::ZipArchive::new(std::fs::File::open(zip)?)?;
    std::fs::create_dir_all(dest)?;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        let relative = entry.enclosed_name().ok_or_else(|| anyhow!("unsafe path in archive: {}", entry.name()))?;
        let path = dest.join(&relative);
        if entry.is_dir() {
            std::fs::create_dir_all(&path)?;
            continue;
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if entry.is_symlink() {
            let mut target = String::new();
            std::io::Read::read_to_string(&mut entry, &mut target)?;
            if !link_stays_inside(&relative, Path::new(&target)) {
                bail!("symlink escapes the archive: {}", entry.name());
            }
            #[cfg(unix)]
            std::os::unix::fs::symlink(&target, &path)?;
            #[cfg(not(unix))]
            bail!("unexpected symlink in archive: {}", entry.name());
            #[cfg(unix)]
            continue;
        }
        let mut out = std::fs::File::create(&path)?;
        std::io::copy(&mut entry, &mut out)?;
        #[cfg(unix)]
        if let Some(mode) = entry.unix_mode() {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode & 0o755))?;
        }
    }
    Ok(())
}

/// Whether a relative symlink at `link` (archive-relative) pointing to `target` stays in the archive.
pub fn link_stays_inside(link: &Path, target: &Path) -> bool {
    if target.is_absolute() {
        return false;
    }
    let mut depth = link.parent().map_or(0, |p| p.components().count()) as i64;
    for component in target.components() {
        match component {
            Component::ParentDir => depth -= 1,
            Component::Normal(_) => depth += 1,
            Component::CurDir => {}
            _ => return false,
        }
        if depth < 0 {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_stable_download_for_a_platform() {
        let versions = json!({"channels": {"Stable": {"version": "158.0.8127.88", "downloads": {"chrome": [
            {"platform": "linux64", "url": "https://storage.googleapis.com/x/linux64/chrome-linux64.zip"},
            {"platform": "mac-arm64", "url": "https://storage.googleapis.com/x/mac-arm64/chrome-mac-arm64.zip"},
        ]}}}});
        let (version, url) = stable_download(&versions, "mac-arm64").unwrap();
        assert_eq!(version, "158.0.8127.88");
        assert!(url.ends_with("chrome-mac-arm64.zip"));
        assert!(stable_download(&versions, "win64").is_err());

        let mut bad = versions.clone();
        bad["channels"]["Stable"]["version"] = json!("../1");
        assert!(stable_download(&bad, "linux64").is_err());
        let mut http = versions;
        http["channels"]["Stable"]["downloads"]["chrome"][0]["url"] = json!("http://x/chrome.zip");
        assert!(stable_download(&http, "linux64").is_err());
    }

    #[test]
    fn parses_goog_hash_headers() {
        let md5 = goog_md5(["crc32c=mhZZug==", "md5=1NeRJyTrZYnJ6vXpRgCh1w=="]).unwrap();
        assert_eq!(hex(&md5), "d4d7912724eb6589c9eaf5e94600a1d7");
        assert_eq!(goog_md5(["crc32c=mhZZug==, md5=1NeRJyTrZYnJ6vXpRgCh1w=="]), Some(md5));
        assert_eq!(goog_md5(["crc32c=mhZZug=="]), None);
    }

    #[test]
    fn executable_paths_match_cft_archives() {
        assert_eq!(executable_in_zip("linux64"), "chrome-linux64/chrome");
        assert_eq!(executable_in_zip("win64"), "chrome-win64/chrome.exe");
        assert!(executable_in_zip("mac-arm64").ends_with("MacOS/Google Chrome for Testing"));
    }

    #[test]
    fn symlinks_must_stay_inside() {
        let link = Path::new("a.app/Contents/Frameworks/F.framework/Versions/Current");
        assert!(link_stays_inside(link, Path::new("158.0")));
        assert!(link_stays_inside(Path::new("a/b/c"), Path::new("../x")));
        assert!(!link_stays_inside(Path::new("a/c"), Path::new("../../x")));
        assert!(!link_stays_inside(Path::new("a"), Path::new("/etc/passwd")));
    }

    #[test]
    fn extracts_and_finds_a_verified_install() {
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("c.zip");
        {
            let mut writer = zip::ZipWriter::new(std::fs::File::create(&zip_path).unwrap());
            let options = zip::write::SimpleFileOptions::default().unix_permissions(0o755);
            writer.add_directory("chrome-linux64/", options).unwrap();
            writer.start_file("chrome-linux64/chrome", options).unwrap();
            writer.write_all(b"#!/bin/sh\n").unwrap();
            writer.finish().unwrap();
        }
        let root = dir.path().join("chrome");
        let install_dir = root.join("1.2.3");
        extract(&zip_path, &install_dir).unwrap();
        let exe = install_dir.join("chrome-linux64/chrome");
        let install = Install {
            version: "1.2.3".into(),
            platform: "linux64".into(),
            zip_sha256: sha256_file(&zip_path).unwrap(),
            executable: "chrome-linux64/chrome".into(),
            executable_sha256: sha256_file(&exe).unwrap(),
        };
        std::fs::write(install_dir.join(MANIFEST), serde_json::to_vec(&install).unwrap()).unwrap();
        assert_eq!(find_installed(&root).unwrap().0, exe);

        std::fs::write(&exe, b"tampered").unwrap();
        assert!(find_installed(&root).is_none());
    }

    /// Downloads the real Stable build: `cargo test -- --ignored bundled_e2e`.
    #[tokio::test]
    #[ignore = "downloads Chrome for Testing"]
    async fn bundled_e2e_installs_and_runs() {
        let dir = tempfile::tempdir().unwrap();
        let stages = std::sync::Mutex::new(Vec::new());
        let progress = |value: Value| stages.lock().unwrap().push(value["stage"].as_str().unwrap_or("").to_owned());
        let exe = install(dir.path(), &progress).await.unwrap();
        let stages = stages.into_inner().unwrap();
        for stage in ["download", "verify", "extract", "done"] {
            assert!(stages.iter().any(|s| s == stage), "{stage} in {stages:?}");
        }
        assert_eq!(find_installed(dir.path()).unwrap().0, exe);
        let output = std::process::Command::new(&exe).arg("--version").output().unwrap();
        assert!(String::from_utf8_lossy(&output.stdout).contains("Chrome"), "{output:?}");
    }

    #[test]
    fn rejects_archive_entries_that_escape() {
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("evil.zip");
        {
            let mut writer = zip::ZipWriter::new(std::fs::File::create(&zip_path).unwrap());
            writer.start_file("../evil", zip::write::SimpleFileOptions::default()).unwrap();
            writer.write_all(b"x").unwrap();
            writer.finish().unwrap();
        }
        assert!(extract(&zip_path, &dir.path().join("out")).is_err());
        assert!(!dir.path().join("evil").exists());
    }
}
