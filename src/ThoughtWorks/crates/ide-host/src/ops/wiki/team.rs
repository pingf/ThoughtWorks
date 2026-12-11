//! Team Markdown exchange is restricted to the trusted window project's Wiki directory.
use super::*;
use ide_store::wiki::{WikiTeamFile, WikiTeamImport};
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;

fn directory(host: &Host, window: &str, space: &str, create: bool) -> IdeResult<TeamDirectory> {
    check(host, window, space, true)?;
    let project = window_project(host, window)
        .filter(|p| project_space(p) == space)
        .ok_or_else(|| IdeError::invalid("team Wiki exchange requires this window's project space"))?;
    project.require_trust()?;
    TeamDirectory::open(&project.root, create).map_err(Into::into)
}

pub fn export(host: &Host, window: &str, space: String) -> IdeResult<Vec<WikiTeamFile>> {
    let directory = directory(host, window, &space, true)?;
    ensure(host, window, &space)?;
    let files = host.wiki().team_export(&space)?;
    for file in &files {
        directory.write(&file.name, &file.markdown)?;
    }
    // Remove only previously exported page filenames. Human notes and generated
    // index/log pages are not part of the exchange format.
    for name in directory.names()? {
        if page_filename(&name) && !files.iter().any(|file| file.name == name) {
            directory.remove(&name)?;
        }
    }
    Ok(files)
}

pub fn import(host: &Host, window: &str, space: String) -> IdeResult<WikiTeamImport> {
    let directory = directory(host, window, &space, false)?;
    let files = directory
        .names()?
        .into_iter()
        .filter(|name| page_filename(name))
        .map(|name| {
            let markdown = directory.read(&name)?;
            Ok(WikiTeamFile { name, markdown })
        })
        .collect::<std::io::Result<Vec<_>>>()?;
    ensure(host, window, &space)?;
    let result = host.wiki().team_import(&space, &files, BY_USER)?;
    changed(host, window, &space);
    Ok(result)
}

#[command(trust = always)]
pub async fn wiki_team_export(host: &Arc<Host>, window: &str, space: String) -> IdeResult<Vec<WikiTeamFile>> {
    run_blocking(host, window, move |h, w| export(h, w, space)).await
}

#[command(trust = always)]
pub async fn wiki_team_import(host: &Arc<Host>, window: &str, space: String) -> IdeResult<WikiTeamImport> {
    run_blocking(host, window, move |h, w| import(h, w, space)).await
}

ide_command::domain!(wiki_team: wiki_team_export, wiki_team_import);

fn page_filename(name: &str) -> bool {
    name.strip_suffix(".md").is_some_and(|id| uuid::Uuid::parse_str(id).is_ok_and(|parsed| parsed.to_string() == id))
}

fn ordinary_file(file: &File) -> std::io::Result<()> {
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("team Wiki pages must be regular files"));
    }
    Ok(())
}

// Resolve each fixed component relative to an open directory descriptor. NOFOLLOW
// applies to every component and file; rename publishes exports without ever opening
// an existing destination for writing, including hard links. Directory replacement
// cannot redirect an operation to a different tree between validation and use.
#[cfg(unix)]
struct TeamDirectory {
    dir: File,
}

#[cfg(unix)]
impl TeamDirectory {
    fn open(root: &Path, create: bool) -> std::io::Result<Self> {
        use rustix::fs::{Mode, OFlags, mkdirat, open, openat};
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let canonical = dunce::canonicalize(root)?;
        let mut dir = File::from(open(&canonical, flags, Mode::empty())?);
        for component in [".thoughtworks", "wiki"] {
            if create {
                match mkdirat(&dir, component, Mode::from_raw_mode(0o755)) {
                    Ok(()) | Err(rustix::io::Errno::EXIST) => {}
                    Err(error) => return Err(error.into()),
                }
            }
            dir = File::from(openat(&dir, component, flags, Mode::empty())?);
        }
        Ok(Self { dir })
    }

    fn names(&self) -> std::io::Result<Vec<String>> {
        let mut names = Vec::new();
        for entry in rustix::fs::Dir::read_from(&self.dir)? {
            let entry = entry?;
            let name = entry.file_name().to_str().map_err(|_| std::io::Error::other("non-UTF-8 team Wiki filename"))?;
            if name != "." && name != ".." {
                names.push(name.to_owned());
            }
        }
        names.sort();
        Ok(names)
    }

    fn open_page(&self, name: &str) -> std::io::Result<File> {
        use rustix::fs::{Mode, OFlags, openat};
        if !page_filename(name) {
            return Err(std::io::Error::other("invalid team Wiki filename"));
        }
        let file = File::from(openat(
            &self.dir,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )?);
        ordinary_file(&file)?;
        Ok(file)
    }

    fn read(&self, name: &str) -> std::io::Result<String> {
        let mut text = String::new();
        self.open_page(name)?.read_to_string(&mut text)?;
        Ok(text)
    }

    fn write(&self, name: &str, text: &str) -> std::io::Result<()> {
        use rustix::fs::{AtFlags, Mode, OFlags, openat, renameat, unlinkat};
        match self.open_page(name) {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let temporary = format!(".{}.tmp", uuid::Uuid::new_v4());
        let mut file = File::from(openat(
            &self.dir,
            temporary.as_str(),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from_raw_mode(0o644),
        )?);
        let result = (|| {
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            renameat(&self.dir, temporary.as_str(), &self.dir, name)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = unlinkat(&self.dir, temporary.as_str(), AtFlags::empty());
        }
        result
    }

    fn remove(&self, name: &str) -> std::io::Result<()> {
        self.open_page(name)?;
        rustix::fs::unlinkat(&self.dir, name, rustix::fs::AtFlags::empty())?;
        Ok(())
    }
}

// Windows keeps every directory handle open without FILE_SHARE_DELETE, so neither
// ancestor can be renamed/replaced while using its path. Reparse points (including
// junctions) are opened as links and rejected, not followed.
#[cfg(windows)]
struct TeamDirectory {
    path: std::path::PathBuf,
    _ancestors: Vec<File>,
}

#[cfg(windows)]
fn windows_open(path: &Path, directory: bool) -> std::io::Result<File> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
        FILE_SHARE_WRITE,
    };
    let file = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | if directory { FILE_FLAG_BACKUP_SEMANTICS } else { 0 })
        .open(path)?;
    let metadata = file.metadata()?;
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 || metadata.is_dir() != directory {
        return Err(std::io::Error::other("linked team Wiki paths are not allowed"));
    }
    Ok(file)
}

#[cfg(windows)]
impl TeamDirectory {
    fn open(root: &Path, create: bool) -> std::io::Result<Self> {
        let mut path = dunce::canonicalize(root)?;
        let mut ancestors = vec![windows_open(&path, true)?];
        for component in [".thoughtworks", "wiki"] {
            path.push(component);
            if create {
                match std::fs::create_dir(&path) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(error) => return Err(error),
                }
            }
            ancestors.push(windows_open(&path, true)?);
        }
        Ok(Self { path, _ancestors: ancestors })
    }

    fn names(&self) -> std::io::Result<Vec<String>> {
        let mut names = std::fs::read_dir(&self.path)?
            .map(|entry| {
                entry?.file_name().into_string().map_err(|_| std::io::Error::other("non-UTF-8 team Wiki filename"))
            })
            .collect::<std::io::Result<Vec<_>>>()?;
        names.sort();
        Ok(names)
    }

    fn open_page(&self, name: &str) -> std::io::Result<File> {
        if !page_filename(name) {
            return Err(std::io::Error::other("invalid team Wiki filename"));
        }
        let file = windows_open(&self.path.join(name), false)?;
        ordinary_file(&file)?;
        Ok(file)
    }

    fn read(&self, name: &str) -> std::io::Result<String> {
        let mut text = String::new();
        self.open_page(name)?.read_to_string(&mut text)?;
        Ok(text)
    }

    fn write(&self, name: &str, text: &str) -> std::io::Result<()> {
        match self.open_page(name) {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let mut file = tempfile::NamedTempFile::new_in(&self.path)?;
        file.write_all(text.as_bytes())?;
        file.as_file().sync_all()?;
        file.persist(self.path.join(name)).map_err(|error| error.error)?;
        Ok(())
    }

    fn remove(&self, name: &str) -> std::io::Result<()> {
        self.open_page(name)?;
        std::fs::remove_file(self.path.join(name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_directory_round_trips_markdown() {
        let root = tempfile::tempdir().unwrap();
        let directory = TeamDirectory::open(root.path(), true).unwrap();
        let name = format!("{}.md", uuid::Uuid::new_v4());
        directory.write(&name, "first").unwrap();
        directory.write(&name, "second").unwrap();
        assert_eq!(directory.read(&name).unwrap(), "second");
        assert_eq!(directory.names().unwrap(), vec![name.clone()]);
        assert!(directory.read("../outside.md").is_err());
        directory.remove(&name).unwrap();
        assert!(directory.names().unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_directory_and_page_symlink_escapes() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        symlink(outside.path(), root.path().join(".thoughtworks")).unwrap();
        assert!(TeamDirectory::open(root.path(), true).is_err());
        std::fs::remove_file(root.path().join(".thoughtworks")).unwrap();
        let directory = TeamDirectory::open(root.path(), true).unwrap();
        let name = format!("{}.md", uuid::Uuid::new_v4());
        let victim = outside.path().join("victim.md");
        std::fs::write(&victim, "outside").unwrap();
        symlink(&victim, root.path().join(".thoughtworks/wiki").join(&name)).unwrap();
        assert!(directory.read(&name).is_err());
        assert!(directory.write(&name, "overwritten").is_err());
        assert!(directory.remove(&name).is_err());
        assert_eq!(std::fs::read_to_string(victim).unwrap(), "outside");
    }

    #[cfg(unix)]
    #[test]
    fn open_directory_cannot_be_redirected_by_replacing_its_path() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let directory = TeamDirectory::open(root.path(), true).unwrap();
        std::fs::rename(root.path().join(".thoughtworks/wiki"), root.path().join("saved-wiki")).unwrap();
        symlink(outside.path(), root.path().join(".thoughtworks/wiki")).unwrap();
        let name = format!("{}.md", uuid::Uuid::new_v4());
        directory.write(&name, "inside").unwrap();
        assert!(!outside.path().join(&name).exists());
        assert_eq!(std::fs::read_to_string(root.path().join("saved-wiki").join(name)).unwrap(), "inside");
    }
}
