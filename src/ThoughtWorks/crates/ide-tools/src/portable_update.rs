//! In-place updates of the Windows unpack-and-run distribution.
//! The signed zip has no enclosing directory: `thoughtworks.exe`, optional
//! `WebView2Loader.dll`, notices, `duckdb/extensions/`, and `server/` live beside it.

use ide_core::{IdeError, IdeResult};
use std::fs;
use std::io::{self, Cursor};
use std::path::{Path, PathBuf};

/// `bytes` must already have passed the updater's signature verification.
pub fn install(exe: &Path, bytes: &[u8]) -> IdeResult<()> {
    let directory = exe.parent().ok_or_else(|| IdeError::invalid("executable has no parent directory"))?;
    let staging = tempfile::Builder::new().prefix(".thoughtworks-update-").tempdir_in(directory)?;
    let files = unpack(bytes, staging.path(), exe)?;
    let mut replaced = Vec::new();
    for (source, target) in files {
        match replace_file(&source, &target) {
            Ok(backup) => replaced.push((target, backup)),
            Err(error) => {
                for (target, backup) in replaced.into_iter().rev() {
                    fs::remove_file(&target)?;
                    if let Some(backup) = backup {
                        fs::rename(&backup, &target).map_err(|restore| {
                            IdeError::internal(format!(
                                "{error}; restore {} from {}: {restore}",
                                target.display(),
                                backup.display()
                            ))
                        })?;
                    }
                }
                return Err(error);
            }
        }
    }
    Ok(())
}

/// Old executables stay locked until their process exits; retry cleanup on the next start.
pub fn cleanup(exe: &Path) {
    for target in [
        exe.to_path_buf(),
        exe.with_file_name("WebView2Loader.dll"),
        exe.with_file_name("NOTICE"),
        exe.with_file_name("THIRD_PARTY_LICENSES.md"),
    ] {
        let _ = fs::remove_file(backup_path(&target));
    }
    for root in [exe.with_file_name("duckdb"), exe.with_file_name("server")] {
        cleanup_resources(&root);
    }
}

fn cleanup_resources(directory: &Path) {
    let Ok(metadata) = fs::symlink_metadata(directory) else { return };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return;
    }
    let Ok(entries) = fs::read_dir(directory) else { return };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else { continue };
        if kind.is_dir() {
            cleanup_resources(&entry.path());
        } else if kind.is_file() && entry.file_name().to_string_lossy().ends_with(".thoughtworks-old") {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn unpack(bytes: &[u8], staging: &Path, exe: &Path) -> IdeResult<Vec<(PathBuf, PathBuf)>> {
    let invalid = |error| IdeError::invalid(format!("portable update archive: {error}"));
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).map_err(invalid)?;
    let directory = exe.parent().ok_or_else(|| IdeError::invalid("executable has no parent directory"))?;
    let mut files = Vec::new();
    let mut names = std::collections::BTreeSet::new();
    let mut has_exe = false;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).map_err(invalid)?;
        let name = entry.name().map_err(invalid)?;
        let name = name.trim_end_matches('/');
        if entry.is_symlink() || !safe_name(name) {
            return Err(IdeError::invalid("portable update contains an unsafe path"));
        }
        let resource = name.starts_with("duckdb/extensions/") || name.starts_with("server/");
        if entry.is_dir() {
            if resource || matches!(name, "duckdb" | "duckdb/extensions" | "server") {
                continue;
            }
            return Err(IdeError::invalid(format!("unexpected portable update directory: {name}")));
        }
        let target = match name {
            "thoughtworks.exe" => {
                has_exe = true;
                exe.to_path_buf()
            }
            "WebView2Loader.dll" | "NOTICE" | "THIRD_PARTY_LICENSES.md" => directory.join(name),
            _ if resource => directory.join(name),
            _ => return Err(IdeError::invalid(format!("unexpected portable update file: {name}"))),
        };
        // Windows paths are case insensitive, even when this code is tested on another OS.
        if !entry.is_file() || !names.insert(target.to_string_lossy().to_lowercase()) {
            return Err(IdeError::invalid("portable update contains a duplicate or non-regular file"));
        }
        for parent in target.ancestors().take_while(|path| *path != directory) {
            match fs::symlink_metadata(parent) {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    return Err(IdeError::invalid("portable update target is a symbolic link"));
                }
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        let source = staging.join(name);
        fs::create_dir_all(source.parent().expect("staged file has a parent"))?;
        let mut file = fs::File::create(&source)?;
        io::copy(&mut entry, &mut file)?;
        file.sync_all()?;
        files.push((source, target));
    }
    if !has_exe {
        return Err(IdeError::invalid("portable update is missing thoughtworks.exe"));
    }
    Ok(files)
}

fn safe_name(name: &str) -> bool {
    !name.contains(['\\', ':', '\0'])
        && name.split('/').all(|part| {
            if part.is_empty() || part == "." || part == ".." || part.ends_with(['.', ' ']) {
                return false;
            }
            let stem = part.split('.').next().unwrap_or_default();
            !["CON", "PRN", "AUX", "NUL"].iter().any(|reserved| stem.eq_ignore_ascii_case(reserved))
                && !(stem.len() == 4
                    && stem
                        .get(..3)
                        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("COM") || prefix.eq_ignore_ascii_case("LPT"))
                    && matches!(stem.as_bytes()[3], b'1'..=b'9'))
        })
}

fn replace_file(source: &Path, target: &Path) -> IdeResult<Option<PathBuf>> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let backup = if target.try_exists()? {
        if !target.is_file() {
            return Err(IdeError::invalid(format!("not an application file: {}", target.display())));
        }
        let backup = backup_path(target);
        if backup.try_exists()? {
            fs::remove_file(&backup)?;
        }
        // Windows forbids overwriting a running exe, but allows renaming it.
        fs::rename(target, &backup)?;
        Some(backup)
    } else {
        None
    };
    if let Err(error) = fs::rename(source, target) {
        if let Some(backup) = &backup {
            fs::rename(backup, target).map_err(|restore| {
                IdeError::internal(format!(
                    "{error}; restore {} from {}: {restore}",
                    target.display(),
                    backup.display()
                ))
            })?;
        }
        return Err(error.into());
    }
    Ok(backup)
}

fn backup_path(target: &Path) -> PathBuf {
    let mut path = target.as_os_str().to_os_string();
    path.push(".thoughtworks-old");
    PathBuf::from(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn package(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, bytes) in files {
            zip.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    #[test]
    fn replaces_application_files_and_preserves_configuration() {
        for name in ["thoughtworks.exe", "我的 IDE.exe"] {
            let tmp = tempfile::tempdir().unwrap();
            let exe = tmp.path().join(name);
            let extension = tmp.path().join("duckdb/extensions/v2/windows_amd64/fts.duckdb_extension");
            fs::create_dir_all(extension.parent().unwrap()).unwrap();
            fs::write(&extension, b"old extension").unwrap();
            fs::write(&exe, b"old exe").unwrap();
            fs::write(tmp.path().join("WebView2Loader.dll"), b"old dll").unwrap();
            fs::write(tmp.path().join("settings.toml"), b"my settings").unwrap();
            fs::create_dir(tmp.path().join("data")).unwrap();
            fs::write(tmp.path().join("data/plugins.json"), b"my plugins").unwrap();
            let bytes = package(&[
                ("thoughtworks.exe", b"new exe"),
                ("WebView2Loader.dll", b"new dll"),
                ("duckdb/extensions/v2/windows_amd64/fts.duckdb_extension", b"new extension"),
                ("server/linux-aarch64/thoughtworks-server", b"server"),
                ("server/abé", b"unicode resource"),
                ("NOTICE", b"notices"),
                ("THIRD_PARTY_LICENSES.md", b"licenses"),
            ]);
            install(&exe, &bytes).unwrap();
            assert_eq!(fs::read(&exe).unwrap(), b"new exe");
            assert_eq!(fs::read(&extension).unwrap(), b"new extension");
            assert_eq!(fs::read(tmp.path().join("server/linux-aarch64/thoughtworks-server")).unwrap(), b"server");
            assert_eq!(fs::read(tmp.path().join("NOTICE")).unwrap(), b"notices");
            assert_eq!(fs::read(tmp.path().join("WebView2Loader.dll")).unwrap(), b"new dll");
            assert_eq!(fs::read(tmp.path().join("settings.toml")).unwrap(), b"my settings");
            assert_eq!(fs::read(tmp.path().join("data/plugins.json")).unwrap(), b"my plugins");
            cleanup(&exe);
            assert!(!backup_path(&exe).exists());
            assert!(!backup_path(&extension).exists());
            assert!(!backup_path(&tmp.path().join("WebView2Loader.dll")).exists());
        }
    }

    #[test]
    fn accepts_an_exe_only_package() {
        let tmp = tempfile::tempdir().unwrap();
        let exe = tmp.path().join("thoughtworks.exe");
        fs::write(&exe, b"old").unwrap();
        install(&exe, &package(&[("thoughtworks.exe", b"new")])).unwrap();
        assert_eq!(fs::read(&exe).unwrap(), b"new");
    }

    #[test]
    fn rejects_incomplete_or_unexpected_payloads_before_changing_files() {
        let tmp = tempfile::tempdir().unwrap();
        let exe = tmp.path().join("thoughtworks.exe");
        fs::write(&exe, b"old").unwrap();
        assert!(install(&exe, &package(&[("WebView2Loader.dll", b"new")])).is_err());
        for name in [
            "settings.toml",
            "../outside.txt",
            "server/../../outside.txt",
            "server/../settings.toml",
            "server\\escape",
            "server/x:stream",
            "server/file.",
            "server/NUL",
            "server/COM1.txt",
            "/server/absolute",
            "duckdb/other/file",
            "server//file",
        ] {
            let files = [("thoughtworks.exe", b"new".as_slice()), (name, b"escape")];
            assert!(install(&exe, &package(&files)).is_err(), "{name}");
            assert_eq!(fs::read(&exe).unwrap(), b"old");
        }
        let duplicate = package(&[("thoughtworks.exe", b"new"), ("server/file", b"a"), ("server/FILE", b"b")]);
        assert!(install(&exe, &duplicate).is_err());
        assert_eq!(fs::read(&exe).unwrap(), b"old");
    }

    #[test]
    fn restores_resources_when_a_later_file_cannot_be_installed() {
        let tmp = tempfile::tempdir().unwrap();
        let exe = tmp.path().join("thoughtworks.exe");
        let extension = tmp.path().join("duckdb/extensions/fts.duckdb_extension");
        fs::create_dir_all(extension.parent().unwrap()).unwrap();
        fs::create_dir(tmp.path().join("WebView2Loader.dll")).unwrap();
        fs::write(&exe, b"old exe").unwrap();
        fs::write(&extension, b"old extension").unwrap();
        let bytes = package(&[
            ("thoughtworks.exe", b"new exe"),
            ("duckdb/extensions/fts.duckdb_extension", b"new extension"),
            ("server/new-resource", b"new resource"),
            ("WebView2Loader.dll", b"new dll"),
        ]);
        assert!(install(&exe, &bytes).is_err());
        assert_eq!(fs::read(&exe).unwrap(), b"old exe");
        assert_eq!(fs::read(&extension).unwrap(), b"old extension");
        assert!(!tmp.path().join("server/new-resource").exists());
    }

    #[cfg(unix)]
    #[test]
    fn resource_links_never_escape_the_application_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let exe = tmp.path().join("thoughtworks.exe");
        fs::write(&exe, b"old exe").unwrap();
        fs::write(outside.path().join("keep.thoughtworks-old"), b"outside").unwrap();
        std::os::unix::fs::symlink(outside.path(), tmp.path().join("server")).unwrap();
        let bytes = package(&[("thoughtworks.exe", b"new exe"), ("server/file", b"escape")]);
        assert!(install(&exe, &bytes).is_err());
        assert_eq!(fs::read(&exe).unwrap(), b"old exe");
        assert!(!outside.path().join("file").exists());
        cleanup(&exe);
        assert_eq!(fs::read(outside.path().join("keep.thoughtworks-old")).unwrap(), b"outside");
    }

    #[cfg(windows)]
    #[test]
    fn updates_a_running_executable_and_restores_on_a_locked_companion() {
        use std::os::windows::fs::OpenOptionsExt;
        use std::process::{Command, Stdio};

        let tmp = tempfile::tempdir().unwrap();
        let exe = tmp.path().join("thoughtworks.exe");
        let ping = Path::new(&std::env::var_os("SystemRoot").unwrap()).join("System32/PING.EXE");
        fs::copy(ping, &exe).unwrap();
        let original = fs::read(&exe).unwrap();
        let dll = tmp.path().join("WebView2Loader.dll");
        fs::write(&dll, b"old dll").unwrap();
        let mut command = Command::new(&exe);
        command.args(["-n", "30", "127.0.0.1"]).stdout(Stdio::null()).stderr(Stdio::null());
        ide_core::process::prepare(&mut command);
        let mut child = command.spawn().unwrap();
        let result = {
            assert!(fs::write(&exe, b"overwrite").is_err(), "fixture must hold the running exe");
            let held = fs::OpenOptions::new().read(true).share_mode(1).open(&dll).unwrap();
            let bytes = package(&[("thoughtworks.exe", b"new exe"), ("WebView2Loader.dll", b"new dll")]);
            assert!(install(&exe, &bytes).is_err());
            assert_eq!(fs::read(&exe).unwrap(), original);
            assert_eq!(fs::read(&dll).unwrap(), b"old dll");
            drop(held);
            install(&exe, &bytes)
        };
        let _ = child.kill();
        let _ = child.wait();
        result.unwrap();
        assert_eq!(fs::read(&exe).unwrap(), b"new exe");
        assert_eq!(fs::read(&dll).unwrap(), b"new dll");
        cleanup(&exe);
        assert!(!backup_path(&exe).exists());
    }

    #[cfg(windows)]
    #[test]
    fn restores_the_old_file_when_the_new_file_cannot_be_moved() {
        use std::os::windows::fs::OpenOptionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let exe = tmp.path().join("thoughtworks.exe");
        let source = tmp.path().join("new.exe");
        fs::write(&exe, b"old").unwrap();
        fs::write(&source, b"new").unwrap();
        let _held = fs::OpenOptions::new().read(true).share_mode(1).open(&source).unwrap();
        assert!(replace_file(&source, &exe).is_err());
        assert_eq!(fs::read(&exe).unwrap(), b"old");
        assert_eq!(fs::read(&source).unwrap(), b"new");
        assert!(!backup_path(&exe).exists());
    }
}
