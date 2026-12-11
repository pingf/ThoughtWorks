//! Versioned ThoughtWorks server distributions, including offline DuckDB extensions.

use crate::process::Http;
use crate::{InstallEvent, fetch_verified, sources};
use ide_core::error::ErrorKind;
use ide_core::{CancellationToken, IdeError, IdeResult};
use sha2::{Digest, Sha256};
use std::io::Read;
#[cfg(test)]
use std::io::Write;
use std::path::{Path, PathBuf};

// Repository origin: git@github.com:pingf/ThoughtWorks.git.
const RELEASES: &str = "https://github.com/pingf/ThoughtWorks/releases/download";
/// The CNB copy of every published release, the updater's other source.
const CNB_RELEASES: &str = "https://cnb.cool/pingf/ThoughtWorks/-/releases/download";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const PROTOCOL_VERSION: u32 = 4;
const DUCKDB_VERSION: &str = "v2.0.1";
const BIN: &str = "thoughtworks-server";
const RECEIPT: &str = "checksums.json";

/// Where [`fetch`] downloads a server from.
#[derive(Clone, Debug, Default)]
pub struct ReleaseSource {
    /// Try the CNB mirror before GitHub (the app's update source is CNB).
    pub prefer_mirror: bool,
    /// The updater's minisign public key (tauri.conf.json `plugins.updater.pubkey`). Releases
    /// sign each server archive with the updater key, so a signed archive verifies whichever
    /// source served it.
    pub updater_pubkey: Option<String>,
}

impl ReleaseSource {
    fn bases(&self) -> [&'static str; 2] {
        if self.prefer_mirror { [CNB_RELEASES, RELEASES] } else { [RELEASES, CNB_RELEASES] }
    }
}

pub const PLATFORMS: &[(&str, &str)] =
    &[("linux", "x86_64"), ("linux", "aarch64"), ("macos", "aarch64"), ("macos", "x86_64")];

pub fn asset_name(os: &str, arch: &str) -> String {
    format!("thoughtworks-server-{os}-{arch}.gz")
}

pub fn extensions_asset_name(os: &str, arch: &str) -> String {
    format!("thoughtworks-server-{os}-{arch}-duckdb-extensions.tar.gz")
}

fn release_url(name: &str) -> String {
    format!("{RELEASES}/v{VERSION}/{name}")
}

pub fn cached_path(app_data: &Path, version: &str, os: &str, arch: &str) -> PathBuf {
    app_data.join("server").join(version).join(format!("{os}-{arch}")).join(BIN)
}

fn extension_platform(os: &str, arch: &str) -> IdeResult<&'static str> {
    match (os, arch) {
        ("linux", "x86_64") => Ok("linux_amd64_musl"),
        ("linux", "aarch64") => Ok("linux_arm64_musl"),
        ("macos", "x86_64") => Ok("osx_amd64"),
        ("macos", "aarch64") => Ok("osx_arm64"),
        _ => Err(IdeError::unavailable(format!("remote development does not support {os}-{arch} hosts"))),
    }
}

fn extension_relative(platform: &str, name: &str) -> PathBuf {
    PathBuf::from("duckdb/extensions").join(DUCKDB_VERSION).join(platform).join(format!("{name}.duckdb_extension"))
}

fn checksum(path: &Path) -> IdeResult<String> {
    let mut hash = Sha256::new();
    let mut file = std::fs::File::open(path)?;
    let mut buffer = [0; 64 * 1024];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    Ok(hex::encode(hash.finalize()))
}

fn verify(path: &Path, text: &str, name: &str) -> IdeResult<()> {
    let expected =
        sources::parse_checksum(text, name).ok_or_else(|| IdeError::unavailable(format!("no SHA-256 for {name}")))?;
    if !checksum(path)?.eq_ignore_ascii_case(&expected) {
        return Err(IdeError::unavailable(format!("SHA-256 mismatch for {name}")));
    }
    Ok(())
}

fn runtime_file(path: &Path) -> bool {
    let mut parts = path.components();
    if parts.next() != Some(std::path::Component::Normal(std::ffi::OsStr::new("runtime"))) {
        return false;
    }
    let Some(std::path::Component::Normal(name)) = parts.next() else {
        return false;
    };
    let Some(name) = name.to_str() else {
        return false;
    };
    parts.next().is_none()
        && !name.starts_with('.')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"_+.-".contains(&b))
        && (name.ends_with(".so")
            || name.contains(".so.")
            || matches!(name, "packages.txt" | "musl-license.txt" | "gcc-license.txt" | "gcc-runtime-exception.txt"))
}

fn package_files(dir: &Path, platform: &str, required: bool) -> IdeResult<Vec<PathBuf>> {
    let mut files = vec![PathBuf::from(BIN)];
    for name in ["fts", "vss", "duckpgq"] {
        let relative = extension_relative(platform, name);
        if dir.join(&relative).is_file() {
            files.push(relative);
        } else if required && name != "duckpgq" {
            return Err(IdeError::unavailable(format!("server distribution lacks {}", relative.display())));
        }
    }
    if required && !dir.join(BIN).is_file() {
        return Err(IdeError::unavailable("server distribution lacks thoughtworks-server"));
    }
    if dir.join("runtime").exists() || dir.join("thoughtworks-server.bin").exists() {
        let loader = match platform {
            "linux_amd64_musl" => "runtime/ld-musl-x86_64.so.1",
            "linux_arm64_musl" => "runtime/ld-musl-aarch64.so.1",
            _ => return Err(IdeError::invalid("bundled musl runtime on a non-musl platform")),
        };
        for required in ["thoughtworks-server.bin", loader] {
            if !dir.join(required).is_file() {
                return Err(IdeError::unavailable(format!("server distribution lacks {required}")));
            }
        }
        files.push(PathBuf::from("thoughtworks-server.bin"));
        for entry in std::fs::read_dir(dir.join("runtime"))? {
            let entry = entry?;
            let relative = PathBuf::from("runtime").join(entry.file_name());
            if !entry.file_type()?.is_file() || !runtime_file(&relative) {
                return Err(IdeError::invalid("unexpected bundled runtime entry"));
            }
            files.push(relative);
        }
    }
    files.sort();
    Ok(files)
}

fn receipt(dir: &Path, platform: &str) -> IdeResult<std::collections::BTreeMap<String, String>> {
    package_files(dir, platform, true)?
        .into_iter()
        .map(|p| {
            let hash = checksum(&dir.join(&p))?;
            Ok((p.to_string_lossy().replace('\\', "/"), hash))
        })
        .collect()
}

fn cache_valid(dir: &Path, platform: &str) -> bool {
    let Ok(saved) = std::fs::read(dir.join(RECEIPT)) else {
        return false;
    };
    let Ok(saved) = serde_json::from_slice::<std::collections::BTreeMap<String, String>>(&saved) else {
        return false;
    };
    receipt(dir, platform).is_ok_and(|actual| actual == saved)
}

/// Resolve in order: explicit override, verified local cache, bundled distribution,
/// checksum-verified assets of this product release. There is no upstream or remote-host fallback.
pub fn resolve(
    app_data: &Path,
    resources: Option<&Path>,
    override_binary: Option<&Path>,
    os: &str,
    arch: &str,
    cancel: &CancellationToken,
    emit: &dyn Fn(InstallEvent),
) -> IdeResult<PathBuf> {
    let platform = extension_platform(os, arch)?;
    if let Some(binary) = override_binary {
        if !binary.is_file() {
            return Err(IdeError::unavailable(format!(
                "THOUGHTWORKS_SERVER_BINARY does not exist: {}",
                binary.display()
            )));
        }
        return Ok(binary.to_owned());
    }
    // Publishing a complete directory must not race between two desktop windows.
    static INSTALL: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _install = INSTALL.lock().map_err(|_| IdeError::internal("server installer lock poisoned"))?;
    let dest = cached_path(app_data, VERSION, os, arch);
    let dir = dest.parent().expect("server cache parent");
    if cache_valid(dir, platform) {
        return Ok(dest);
    }
    let parent = dir.parent().expect("version cache parent");
    std::fs::create_dir_all(parent)?;
    let staging = tempfile_dir(parent)?;
    let result = (|| {
        let bundled = resources
            .map(|r| r.join("server").join(format!("{os}-{arch}")))
            .filter(|r| r.join("thoughtworks-server.gz").is_file());
        let (binary, extensions) = if let Some(bundle) = bundled {
            let binary = bundle.join("thoughtworks-server.gz");
            let extensions = bundle.join("duckdb-extensions.tar.gz");
            verify(
                &binary,
                &std::fs::read_to_string(bundle.join("thoughtworks-server.gz.sha256"))?,
                &asset_name(os, arch),
            )?;
            verify(
                &extensions,
                &std::fs::read_to_string(bundle.join("duckdb-extensions.tar.gz.sha256"))?,
                &extensions_asset_name(os, arch),
            )?;
            (binary, extensions)
        } else {
            let http = Http::new(&ide_core::tool_path::search_path())?;
            let download = |name: String| -> IdeResult<PathBuf> {
                let url = release_url(&name);
                let checksum_url = format!("{url}.sha256");
                let sha256 = sources::parse_checksum(&http.get_text(&checksum_url, cancel)?, &name)
                    .ok_or_else(|| IdeError::unavailable(format!("no SHA-256 for {name} at {checksum_url}")))?;
                // The remote server binary is not part of Tools › Download sources: it always comes
                // from its own release.
                fetch_verified(
                    &Default::default(),
                    &http,
                    &sources::Download {
                        version: VERSION.to_owned(),
                        checksum_url: None,
                        name,
                        url,
                        size: None,
                        sha256: Some(sha256),
                    },
                    &staging,
                    cancel,
                    emit,
                )
            };
            (download(asset_name(os, arch))?, download(extensions_asset_name(os, arch))?)
        };
        let package = staging.join("package");
        std::fs::create_dir(&package)?;
        unpack(&binary, &extensions, &package, os, arch)?;
        let sums = receipt(&package, platform)?;
        std::fs::write(
            package.join(RECEIPT),
            serde_json::to_vec(&sums).map_err(|e| IdeError::internal(e.to_string()))?,
        )?;
        if dir.exists() {
            std::fs::remove_dir_all(dir)?;
        }
        std::fs::rename(package, dir)?;
        Ok(dest.clone())
    })();
    let _ = std::fs::remove_dir_all(&staging);
    result.map_err(|e: IdeError| IdeError::unavailable(format!(
        "no complete ThoughtWorks server {VERSION} for {os}-{arch}: {}. Set THOUGHTWORKS_SERVER_BINARY to a local build, with sibling duckdb/extensions", e.message
    )))
}

/// The server of `version` for `os`-`arch`: the cached download, or the release
/// asset downloaded now. A signed archive (`.sig`, the updater key) is taken from `source`'s
/// preferred host first, then the other; a release without signatures falls back to GitHub
/// and its `.sha256`.
pub fn fetch(
    app_data: &Path,
    version: &str,
    os: &str,
    arch: &str,
    source: &ReleaseSource,
    cancel: &CancellationToken,
    emit: &dyn Fn(InstallEvent),
) -> IdeResult<PathBuf> {
    if !PLATFORMS.contains(&(os, arch)) {
        return Err(IdeError::unavailable(format!("remote development does not support {os}-{arch} hosts")));
    }
    let dest = cached_path(app_data, version, os, arch);
    if dest.is_file() {
        return Ok(dest);
    }
    let parent = dest.parent().expect("server cache parent");
    std::fs::create_dir_all(parent)?;
    let staging = tempfile_dir(parent)?;
    let name = asset_name(os, arch);
    let url = format!("{RELEASES}/v{version}/{name}");
    let result = (|| {
        let http = Http::new(&ide_core::tool_path::search_path())?.https_only();
        if let Some(pubkey) = source.updater_pubkey.as_deref()
            && let Some(archive) = fetch_signed(&http, source.bases(), version, &name, pubkey, &staging, cancel, emit)?
        {
            return install(&archive, &staging, &dest);
        }
        // The binary runs on the remote host: never install it unverified.
        let checksum_url = format!("{url}.sha256");
        let sha256 = sources::parse_checksum(&http.get_text(&checksum_url, cancel)?, &name)
            .ok_or_else(|| IdeError::unavailable(format!("no SHA-256 for {name} at {checksum_url}")))?;
        let dl = sources::Download {
            version: version.to_owned(),
            checksum_url: None,
            name,
            url,
            size: None,
            sha256: Some(sha256),
        };
        // The remote server binary is not part of Tools › Download sources: it always comes
        // from its own release.
        let archive = fetch_verified(&Default::default(), &http, &dl, &staging, cancel, emit)?;
        install(&archive, &staging, &dest)
    })();
    let _ = std::fs::remove_dir_all(&staging);
    result
}

fn unpack(binary: &Path, extensions: &Path, package: &Path, os: &str, arch: &str) -> IdeResult<()> {
    let mut gz = flate2::read::GzDecoder::new(std::fs::File::open(binary)?);
    std::io::copy(&mut gz, &mut std::fs::File::create(package.join(BIN))?)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(package.join(BIN), std::fs::Permissions::from_mode(0o755))?;
    }
    let platform = extension_platform(os, arch)?;
    let prefix = PathBuf::from("server").join(format!("{os}-{arch}"));
    let allowed: Vec<_> = ["fts", "vss", "duckpgq"].map(|n| extension_relative(platform, n)).into();
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(std::fs::File::open(extensions)?));
    let mut seen = std::collections::BTreeSet::new();
    for entry in archive.entries()? {
        let mut entry = entry?;
        if entry.header().entry_type().is_dir() {
            continue;
        }
        let path = entry.path()?.into_owned();
        let relative =
            path.strip_prefix(&prefix).map_err(|_| IdeError::invalid("unexpected server extension archive path"))?;
        let runtime = os == "linux" && (relative == Path::new("thoughtworks-server.bin") || runtime_file(relative));
        if !entry.header().entry_type().is_file()
            || !(allowed.iter().any(|p| p == relative) || runtime)
            || !seen.insert(relative.to_owned())
        {
            return Err(IdeError::invalid(format!("unexpected server extension archive entry: {}", path.display())));
        }
        let dest = package.join(relative);
        std::fs::create_dir_all(dest.parent().expect("extension parent"))?;
        std::io::copy(&mut entry, &mut std::fs::File::create(&dest)?)?;
        #[cfg(unix)]
        if runtime {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o755))?;
        }
    }
    package_files(package, platform, true)?;
    Ok(())
}

/// A single tar stream is installed atomically by SSH, WSL and containers. Its digest
/// includes extensions, so an extension change cannot reuse a binary-only installation.
/// Explicit binary overrides may omit extensions for legacy-server compatibility.
pub fn transfer_archive(binary: &Path, os: &str, arch: &str) -> IdeResult<(Vec<u8>, String)> {
    let platform = extension_platform(os, arch)?;
    let parent = binary.parent().ok_or_else(|| IdeError::invalid("server binary has no parent"))?;
    let mut archive = tar::Builder::new(Vec::new());
    let mut append = |name: &Path, source: &Path, mode: u32| -> IdeResult<()> {
        let mut file = std::fs::File::open(source)?;
        let mut header = tar::Header::new_gnu();
        header.set_size(file.metadata()?.len());
        header.set_mode(mode);
        header.set_mtime(0);
        header.set_cksum();
        archive.append_data(&mut header, name, &mut file)?;
        Ok(())
    };
    append(Path::new(BIN), binary, 0o755)?;
    for relative in package_files(parent, platform, false)? {
        if relative == Path::new(BIN) {
            continue;
        }
        let executable = relative == Path::new("thoughtworks-server.bin") || runtime_file(&relative);
        append(&relative, &parent.join(&relative), if executable { 0o755 } else { 0o644 })?;
    }
    let data = archive.into_inner()?;
    let build = hex::encode(Sha256::digest(&data));
    Ok((data, build))
}

/// The archive from the first of `bases` that has a signature for it, verified against
/// `pubkey`. `None` when no source has a signature (a release built without the updater key);
/// an error when a signature exists but no source served an archive that matches it.
#[allow(clippy::too_many_arguments)]
fn fetch_signed(
    http: &Http,
    bases: [&str; 2],
    version: &str,
    name: &str,
    pubkey: &str,
    staging: &Path,
    cancel: &CancellationToken,
    emit: &dyn Fn(InstallEvent),
) -> IdeResult<Option<PathBuf>> {
    let archive = staging.join(name);
    let mut failures = Vec::new();
    for base in bases {
        if cancel.is_cancelled() {
            return Err(IdeError::cancelled());
        }
        let url = format!("{base}/v{version}/{name}");
        let signature = match http.get_text_or_empty_on_404(&format!("{url}.sig"), cancel) {
            Ok(text) if !text.trim().is_empty() => text,
            Ok(_) => continue,
            Err(e) if e.kind == ErrorKind::Cancelled => return Err(e),
            Err(e) => {
                failures.push(format!("{url}.sig: {}", e.message));
                continue;
            }
        };
        let _ = std::fs::remove_file(&archive);
        let checked = http
            .download(&url, &archive, None, cancel, emit)
            .and_then(|()| Ok(std::fs::read(&archive)?))
            .and_then(|bytes| verify_signature(pubkey, &bytes, &signature).map_err(IdeError::unavailable));
        match checked {
            Ok(()) => return Ok(Some(archive)),
            Err(e) if e.kind == ErrorKind::Cancelled => return Err(e),
            Err(e) => failures.push(format!("{url}: {}", e.message)),
        }
    }
    if failures.is_empty() {
        return Ok(None);
    }
    Err(IdeError::unavailable(format!("no verified {name}: {}", failures.join("; "))))
}

/// Checks `data` against a Tauri updater signature: both the key and the `.sig` file are the
/// base64 of minisign's text format.
fn verify_signature(pubkey: &str, data: &[u8], signature: &str) -> Result<(), String> {
    use base64::Engine as _;
    let decode = |text: &str, what: &str| {
        base64::engine::general_purpose::STANDARD
            .decode(text.trim())
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .ok_or_else(|| format!("unreadable {what}"))
    };
    let key = minisign_verify::PublicKey::decode(&decode(pubkey, "public key")?).map_err(|e| e.to_string())?;
    let signature = minisign_verify::Signature::decode(&decode(signature, "signature")?).map_err(|e| e.to_string())?;
    key.verify(data, &signature, true).map_err(|_| "the signature does not match".to_owned())
}

/// Unpacks the verified `archive` into the cache entry `dest`.
fn install(archive: &Path, staging: &Path, dest: &Path) -> IdeResult<PathBuf> {
    let unpacked = staging.join(BIN);
    let mut gz = flate2::read::GzDecoder::new(std::fs::File::open(archive)?);
    std::io::copy(&mut gz, &mut std::fs::File::create(&unpacked)?)?;
    drop(gz);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&unpacked, std::fs::Permissions::from_mode(0o755))?;
    }
    std::fs::rename(&unpacked, dest)?;
    // The executable is the cache entry; keeping the archive only optimizes SSH uploads.
    let _ = std::fs::rename(archive, dest.with_extension("gz"));
    Ok(dest.to_path_buf())
}

/// The cached release gzip, if it unpacks to the selected server binary.
pub fn matching_archive(binary: &Path, expected: blake3::Hash) -> Option<Vec<u8>> {
    let archive = binary.with_extension("gz");
    let binary_size = binary.metadata().ok()?.len();
    let meta = archive.metadata().ok()?;
    if !meta.is_file() || meta.len() >= binary_size {
        return None;
    }
    let mut packed = Vec::with_capacity(meta.len().try_into().ok()?);
    std::fs::File::open(archive).ok()?.take(binary_size).read_to_end(&mut packed).ok()?;
    if packed.len() as u64 >= binary_size {
        return None;
    }
    // The receiver decodes every gzip member. Read one byte past the expected size
    // so a correct-sized stream still has its trailer and any remaining input checked.
    let gzip = flate2::read::MultiGzDecoder::new(packed.as_slice());
    let mut hash = blake3::Hasher::new();
    let decoded_size = std::io::copy(&mut gzip.take(binary_size.checked_add(1)?), &mut hash).ok()?;
    (decoded_size == binary_size && hash.finalize() == expected).then_some(packed)
}

fn tempfile_dir(parent: &Path) -> IdeResult<PathBuf> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = parent.join(format!(".download-{}-{n}", std::process::id()));
    std::fs::create_dir(&dir)?;
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bundle(root: &Path, os: &str, arch: &str) -> PathBuf {
        let dir = root.join("server").join(format!("{os}-{arch}"));
        std::fs::create_dir_all(&dir).unwrap();
        let binary = dir.join("thoughtworks-server.gz");
        let mut gz =
            flate2::write::GzEncoder::new(std::fs::File::create(&binary).unwrap(), flate2::Compression::default());
        gz.write_all(b"own-server").unwrap();
        gz.finish().unwrap();
        let extensions = dir.join("duckdb-extensions.tar.gz");
        let gz =
            flate2::write::GzEncoder::new(std::fs::File::create(&extensions).unwrap(), flate2::Compression::default());
        let mut tar = tar::Builder::new(gz);
        for name in ["fts", "vss"] {
            let path = PathBuf::from("server")
                .join(format!("{os}-{arch}"))
                .join(extension_relative(extension_platform(os, arch).unwrap(), name));
            let mut header = tar::Header::new_gnu();
            header.set_size(3);
            header.set_mode(0o644);
            header.set_cksum();
            tar.append_data(&mut header, path, &b"ext"[..]).unwrap();
        }
        tar.into_inner().unwrap().finish().unwrap();
        for (path, name) in [(&binary, asset_name(os, arch)), (&extensions, extensions_asset_name(os, arch))] {
            std::fs::write(
                path.with_file_name(format!("{}.sha256", path.file_name().unwrap().to_string_lossy())),
                format!("{}  {name}\n", checksum(path).unwrap()),
            )
            .unwrap();
        }
        dir
    }

    // A throwaway key pair and a signature of PAYLOAD, made with `tauri signer generate` / `sign`.
    const PUBKEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IEFDRjEyM0Y5NkQ2N0MxQzIKUldUQ3dXZHQrU1B4ckljNDNHNXR6QnBUQUI2WUVuSlZtNVk0cVYveGpmcEQ3cG1yYzlJN2thK24K";
    const PAYLOAD: &[u8] = b"openidea-server test payload\n";
    const SIGNATURE: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVUQ3dXZHQrU1B4ckZwcVlHejllNUl1T3h3Nk1ybVNPeWh6dTR5dXBwRmNSblE0ODBWZkdRLzZPZU16Y3NBN1hnbnpBNTk3K0VZQlk0bGkyaFlJdklQc3ZWWFdwK2F0ZEE0PQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk1OTYxNTY5CWZpbGU6cGF5bG9hZC5negpBNm52UVFPdEczK3NLZnVyOXBtVk1uUnFnYUNyRXF1bWpYbWN2RGt1SFEwV0x1b0dxb204RjJIYmo2dWlmSUtqaXdWdnRXVk9BYnpZQWFXM2JVVEhCdz09Cg==";

    #[test]
    fn archives_verify_against_the_updater_key() {
        assert_eq!(verify_signature(PUBKEY, PAYLOAD, SIGNATURE), Ok(()));
        assert_eq!(verify_signature(PUBKEY, PAYLOAD, &format!("{SIGNATURE}\n")), Ok(()));
        assert!(verify_signature(PUBKEY, b"tampered payload\n", SIGNATURE).is_err());
        assert!(verify_signature(PUBKEY, PAYLOAD, "not base64!").is_err());
    }

    #[test]
    fn the_preferred_source_comes_first() {
        let github = ReleaseSource::default();
        assert_eq!(github.bases(), [RELEASES, CNB_RELEASES]);
        let cnb = ReleaseSource { prefer_mirror: true, updater_pubkey: None };
        assert_eq!(cnb.bases(), [CNB_RELEASES, RELEASES]);
    }

    #[test]
    fn own_release_matches_product_and_platform() {
        for &(os, arch) in PLATFORMS {
            assert_eq!(
                release_url(&asset_name(os, arch)),
                format!(
                    "https://github.com/pingf/ThoughtWorks/releases/download/v{VERSION}/thoughtworks-server-{os}-{arch}.gz"
                )
            );
        }
    }

    #[test]
    fn override_then_cache_then_bundle_and_corruption_is_repaired_offline() {
        let tmp = tempfile::tempdir().unwrap();
        let resources = tmp.path().join("resources");
        let data = tmp.path().join("cache");
        let bundle = bundle(&resources, "linux", "x86_64");
        let override_bin = tmp.path().join("override");
        std::fs::write(&override_bin, b"override").unwrap();
        let resolve = |override_binary: Option<&Path>, resources: Option<&Path>| {
            resolve(&data, resources, override_binary, "linux", "x86_64", &CancellationToken::new(), &|_| {})
        };
        assert_eq!(resolve(Some(&override_bin), Some(&resources)).unwrap(), override_bin);
        assert!(!data.exists());
        let bin = resolve(None, Some(&resources)).unwrap();
        assert_eq!(std::fs::read(&bin).unwrap(), b"own-server");
        assert_eq!(resolve(None, None).unwrap(), bin, "complete cache works offline");
        std::fs::write(&bin, b"corrupted").unwrap();
        assert_eq!(resolve(None, Some(&resources)).unwrap(), bin);
        assert_eq!(std::fs::read(&bin).unwrap(), b"own-server");
        std::fs::remove_file(bin.parent().unwrap().join(RECEIPT)).unwrap();
        std::fs::write(bundle.join("thoughtworks-server.gz"), b"tampered").unwrap();
        assert!(resolve(None, Some(&resources)).unwrap_err().message.contains("SHA-256 mismatch"));
    }

    #[test]
    fn transfer_includes_extensions_and_changes_identity_with_them() {
        let tmp = tempfile::tempdir().unwrap();
        let resources = tmp.path().join("resources");
        bundle(&resources, "linux", "aarch64");
        let binary = resolve(
            &tmp.path().join("cache"),
            Some(&resources),
            None,
            "linux",
            "aarch64",
            &CancellationToken::new(),
            &|_| {},
        )
        .unwrap();
        let (data, first) = transfer_archive(&binary, "linux", "aarch64").unwrap();
        let mut archive = tar::Archive::new(data.as_slice());
        let paths: Vec<_> = archive.entries().unwrap().map(|e| e.unwrap().path().unwrap().into_owned()).collect();
        assert_eq!(paths.len(), 3);
        let ext = binary.parent().unwrap().join(extension_relative("linux_arm64_musl", "fts"));
        std::fs::write(ext, b"changed").unwrap();
        let (_, second) = transfer_archive(&binary, "linux", "aarch64").unwrap();
        assert_ne!(first, second);
    }

    #[test]
    fn incomplete_or_linked_extension_archives_are_never_published() {
        let tmp = tempfile::tempdir().unwrap();
        let resources = tmp.path().join("resources");
        let dir = bundle(&resources, "linux", "x86_64");
        let ext = dir.join("duckdb-extensions.tar.gz");
        let cache = tmp.path().join("cache");
        for linked in [false, true] {
            let gz =
                flate2::write::GzEncoder::new(std::fs::File::create(&ext).unwrap(), flate2::Compression::default());
            let mut archive = tar::Builder::new(gz);
            if linked {
                let mut header = tar::Header::new_gnu();
                header.set_entry_type(tar::EntryType::Symlink);
                header.set_size(0);
                header.set_mode(0o644);
                header.set_link_name("/tmp/outside").unwrap();
                header.set_cksum();
                archive
                    .append_data(
                        &mut header,
                        "server/linux-x86_64/duckdb/extensions/v2.0.1/linux_amd64_musl/fts.duckdb_extension",
                        std::io::empty(),
                    )
                    .unwrap();
            }
            archive.into_inner().unwrap().finish().unwrap();
            std::fs::write(
                dir.join("duckdb-extensions.tar.gz.sha256"),
                format!("{}  {}\n", checksum(&ext).unwrap(), extensions_asset_name("linux", "x86_64")),
            )
            .unwrap();
            let error = resolve(&cache, Some(&resources), None, "linux", "x86_64", &CancellationToken::new(), &|_| {})
                .unwrap_err();
            assert!(
                error.message.contains(if linked { "unexpected server extension archive entry" } else { "lacks" }),
                "{}",
                error.message
            );
            assert!(!cached_path(&cache, VERSION, "linux", "x86_64").exists());
        }
    }

    #[test]
    fn musl_runtime_is_checksummed_transferred_and_required_as_a_unit() {
        let tmp = tempfile::tempdir().unwrap();
        let resources = tmp.path().join("resources");
        bundle(&resources, "linux", "x86_64");
        let binary = resolve(
            &tmp.path().join("cache"),
            Some(&resources),
            None,
            "linux",
            "x86_64",
            &CancellationToken::new(),
            &|_| {},
        )
        .unwrap();
        let root = binary.parent().unwrap();
        std::fs::create_dir(root.join("runtime")).unwrap();
        let loader = root.join("runtime/ld-musl-x86_64.so.1");
        std::fs::write(&loader, b"loader").unwrap();
        assert!(package_files(root, "linux_amd64_musl", true).is_err());
        std::fs::write(root.join("thoughtworks-server.bin"), b"ELF").unwrap();
        let hashes = receipt(root, "linux_amd64_musl").unwrap();
        std::fs::write(root.join(RECEIPT), serde_json::to_vec(&hashes).unwrap()).unwrap();
        assert!(cache_valid(root, "linux_amd64_musl"));
        let (data, first) = transfer_archive(&binary, "linux", "x86_64").unwrap();
        let mut archive = tar::Archive::new(data.as_slice());
        let paths: Vec<_> = archive.entries().unwrap().map(|e| e.unwrap().path().unwrap().into_owned()).collect();
        assert!(paths.contains(&PathBuf::from("thoughtworks-server.bin")));
        assert!(paths.contains(&PathBuf::from("runtime/ld-musl-x86_64.so.1")));
        std::fs::write(&loader, b"changed").unwrap();
        assert!(!cache_valid(root, "linux_amd64_musl"));
        assert_ne!(first, transfer_archive(&binary, "linux", "x86_64").unwrap().1);
        assert!(package_files(root, "osx_arm64", true).is_err());
        for forbidden in ["runtime/../escape.so", "runtime/nested/escape.so", "runtime/.hidden.so", "runtime/start.sh"]
        {
            assert!(!runtime_file(Path::new(forbidden)), "{forbidden}");
        }
    }

    #[test]
    fn invalid_override_and_unsupported_platform_fail_without_network() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("missing");
        assert!(
            resolve(tmp.path(), None, Some(&missing), "linux", "x86_64", &CancellationToken::new(), &|_| {}).is_err()
        );
        assert!(
            resolve(tmp.path(), None, None, "freebsd", "x86_64", &CancellationToken::new(), &|_| {})
                .unwrap_err()
                .message
                .contains("freebsd-x86_64")
        );
    }

    #[test]
    fn cached_archive_must_decode_to_the_selected_build() {
        let pack = |bytes: &[u8]| {
            let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
            gzip.write_all(bytes).unwrap();
            gzip.finish().unwrap()
        };
        let tmp = tempfile::tempdir().unwrap();
        let binary = tmp.path().join(BIN);
        let archive = binary.with_extension("gz");
        let payload = [b'a'; 4096];
        let expected = blake3::hash(&payload);
        std::fs::write(&binary, payload).unwrap();
        assert!(matching_archive(&binary, expected).is_none());

        let gzip = pack(&payload);
        std::fs::write(&archive, &gzip).unwrap();
        assert_eq!(matching_archive(&binary, expected), Some(gzip.clone()));

        let extra_member = pack(b"extra output");
        for invalid in [
            pack(&[b'b'; 4096]),
            gzip[..gzip.len() - 1].to_vec(),
            [gzip.as_slice(), &extra_member].concat(),
            [gzip.as_slice(), b"trailing junk"].concat(),
        ] {
            std::fs::write(&archive, &invalid).unwrap();
            assert!(matching_archive(&binary, expected).is_none());
        }
    }

    #[test]
    fn unsupported_hosts_are_refused_without_downloading() {
        let tmp = tempfile::tempdir().unwrap();
        let e = fetch(
            tmp.path(),
            "1.2.3",
            "freebsd",
            "x86_64",
            &ReleaseSource::default(),
            &CancellationToken::new(),
            &|_| {},
        )
        .unwrap_err();
        assert!(e.message.contains("freebsd-x86_64"), "{e:?}");
    }
}
