//! Raw file bytes for the image viewer and hex view (see `ide_vfs::bytes`).
use crate::Host;
use ide_command::command;

use crate::ops::doc::blocking;
use ide_core::{IdeError, IdeResult};
use ide_vfs::{ByteRange, EntryKind, FileProbe};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Fixed little-endian header of [`read_range_framed`]: `offset: u64` + `total: u64`.
pub const RAW_RANGE_HEADER_LEN: usize = 16;

/// Size and text/binary classification, from the file's head only.
#[command(trust = always)]
pub async fn fs_probe(path: PathBuf) -> IdeResult<FileProbe> {
    blocking(move || ide_vfs::probe(&path)).await
}

/// Up to `len` bytes from `offset` (capped per call), base64-encoded.
#[command(trust = always)]
pub async fn fs_read_range(path: PathBuf, offset: u64, len: u32) -> IdeResult<ByteRange> {
    blocking(move || ide_vfs::read_range(&path, offset, len)).await
}

/// An image file as a `data:` URL.
#[command(trust = always)]
pub async fn fs_read_image(host: &Host, path: PathBuf) -> IdeResult<String> {
    // A network path is read only from a share an open project is on: the path may come from
    // Markdown, and opening a share signs in to its server.
    let opened: Vec<PathBuf> = host.projects().iter().map(|project| project.root.clone()).collect();
    blocking(move || ide_vfs::read_data_url(&path, &opened)).await
}

/// Looks up an archive entry's uncompressed size from the cached central directory
/// without decompressing the entry.
fn archive_entry_size(archive: &Path, entry: &str) -> IdeResult<u64> {
    let (parent, name) = match entry.rsplit_once('/') {
        Some((dir, file)) => (dir, file),
        None => ("", entry),
    };
    let entries = ide_vfs::read_archive_dir(archive, parent)?;
    let found = entries
        .into_iter()
        .find(|e| e.name == name)
        .ok_or_else(|| IdeError::not_found(format!("{entry} not found in {}", archive.display())))?;
    if found.kind == EntryKind::Dir {
        return Err(IdeError::invalid(format!("{entry} is a directory")));
    }
    Ok(found.size)
}

/// Entry bytes of an archive path (`<archive>!/<entry>`), `None` for ordinary paths.
fn archive_bytes(path: &Path, limit: u64) -> IdeResult<Option<Vec<u8>>> {
    let Some((archive, entry)) = ide_vfs::split_archive_path(path) else { return Ok(None) };
    let size = archive_entry_size(&archive, &entry)?;
    if size > limit {
        return Err(IdeError::invalid(format!("{} is too large ({} MiB)", path.display(), size / (1024 * 1024))));
    }
    Ok(Some(ide_vfs::read_archive_entry(&archive, &entry)?.0))
}

/// Reads up to `len` bytes (capped at [`ide_vfs::MAX_RANGE_LEN`]) from `offset` into a raw
/// binary IPC frame: `[offset: u64 LE][total: u64 LE][raw bytes]`.
pub fn read_range_framed_sync(path: &Path, offset: u64, len: u32) -> IdeResult<Vec<u8>> {
    if let Some(bytes) = archive_bytes(path, ide_vfs::MAX_OPEN_SIZE)? {
        let total = bytes.len() as u64;
        let offset = offset.min(total);
        let end = (offset + u64::from(len.min(ide_vfs::MAX_RANGE_LEN))).min(total);
        let slice = &bytes[offset as usize..end as usize];
        let mut out = Vec::with_capacity(RAW_RANGE_HEADER_LEN + slice.len());
        out.extend_from_slice(&offset.to_le_bytes());
        out.extend_from_slice(&total.to_le_bytes());
        out.extend_from_slice(slice);
        return Ok(out);
    }
    let mut file = File::open(path)?;
    let total = file.metadata()?.len();
    let offset = offset.min(total);
    let len = u64::from(len.min(ide_vfs::MAX_RANGE_LEN)).min(total - offset);
    file.seek(SeekFrom::Start(offset))?;
    let mut out = Vec::with_capacity(RAW_RANGE_HEADER_LEN + len as usize);
    out.extend_from_slice(&offset.to_le_bytes());
    out.extend_from_slice(&total.to_le_bytes());
    file.take(len).read_to_end(&mut out)?;
    Ok(out)
}

/// Async wrapper around [`read_range_framed_sync`] for raw desktop binary IPC.
pub async fn read_range_framed(path: PathBuf, offset: u64, len: u32) -> IdeResult<Vec<u8>> {
    blocking(move || read_range_framed_sync(&path, offset, len)).await
}

/// Reads a supported image file into a raw binary IPC frame:
/// `[mime_len: u16 LE][mime UTF-8 bytes][raw image bytes]`.
/// Enforces the same [`ide_vfs::content_path_allowed`], MIME, and [`ide_vfs::MAX_IMAGE_SIZE`]
/// checks as [`ide_vfs::read_data_url`].
pub fn read_image_framed_sync(path: &Path, opened: &[PathBuf]) -> IdeResult<Vec<u8>> {
    if !ide_vfs::content_path_allowed(path, opened) {
        return Err(IdeError::invalid(format!("{} is not on a local drive or an opened share", path.display())));
    }
    let mime =
        ide_vfs::image_mime(path).ok_or_else(|| IdeError::invalid(format!("{} is not a supported image", path.display())))?;
    let mime_bytes = mime.as_bytes();
    let mime_len = u16::try_from(mime_bytes.len())
        .map_err(|_| IdeError::internal("image MIME header exceeds u16 length"))?;
    if let Some(bytes) = archive_bytes(path, ide_vfs::MAX_IMAGE_SIZE)? {
        let mut out = Vec::with_capacity(2 + mime_bytes.len() + bytes.len());
        out.extend_from_slice(&mime_len.to_le_bytes());
        out.extend_from_slice(mime_bytes);
        out.extend_from_slice(&bytes);
        return Ok(out);
    }
    let meta = fs::metadata(path)?;
    if meta.len() > ide_vfs::MAX_IMAGE_SIZE {
        return Err(IdeError::invalid(format!(
            "{} is too large to preview ({} MiB)",
            path.display(),
            meta.len() / (1024 * 1024)
        )));
    }
    let file = File::open(path)?;
    let mut out = Vec::with_capacity(2 + mime_bytes.len() + meta.len() as usize);
    out.extend_from_slice(&mime_len.to_le_bytes());
    out.extend_from_slice(mime_bytes);
    file.take(ide_vfs::MAX_IMAGE_SIZE + 1).read_to_end(&mut out)?;
    if (out.len() - 2 - mime_bytes.len()) as u64 > ide_vfs::MAX_IMAGE_SIZE {
        return Err(IdeError::invalid(format!(
            "{} is too large to preview ({} MiB)",
            path.display(),
            ide_vfs::MAX_IMAGE_SIZE / (1024 * 1024)
        )));
    }
    Ok(out)
}

/// Async wrapper around [`read_image_framed_sync`] for raw desktop binary IPC.
pub async fn read_image_framed(host: &Host, path: PathBuf) -> IdeResult<Vec<u8>> {
    let opened: Vec<PathBuf> = host.projects().iter().map(|project| project.root.clone()).collect();
    blocking(move || read_image_framed_sync(&path, &opened)).await
}

ide_command::domain!(bytes: fs_probe, fs_read_image, fs_read_range);

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_range_frame(frame: &[u8]) -> (u64, u64, &[u8]) {
        assert!(frame.len() >= RAW_RANGE_HEADER_LEN);
        let offset = u64::from_le_bytes(frame[0..8].try_into().unwrap());
        let total = u64::from_le_bytes(frame[8..16].try_into().unwrap());
        (offset, total, &frame[16..])
    }

    fn decode_image_frame(frame: &[u8]) -> (&str, &[u8]) {
        assert!(frame.len() >= 2);
        let mime_len = u16::from_le_bytes(frame[0..2].try_into().unwrap()) as usize;
        let mime = std::str::from_utf8(&frame[2..2 + mime_len]).unwrap();
        (mime, &frame[2 + mime_len..])
    }

    #[test]
    fn read_range_framed_matches_file_bounds() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("data.bin");
        fs::write(&file, b"0123456789").unwrap();

        let mid = read_range_framed_sync(&file, 4, 3).unwrap();
        assert_eq!(decode_range_frame(&mid), (4, 10, b"456".as_slice()));

        let tail = read_range_framed_sync(&file, 8, 100).unwrap();
        assert_eq!(decode_range_frame(&tail), (8, 10, b"89".as_slice()));

        let past = read_range_framed_sync(&file, 50, 10).unwrap();
        assert_eq!(decode_range_frame(&past), (10, 10, b"".as_slice()));
    }

    #[test]
    fn read_image_framed_validates_mime_and_returns_raw_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let png = dir.path().join("shot.PNG");
        let raw = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        fs::write(&png, raw).unwrap();

        let frame = read_image_framed_sync(&png, &[]).unwrap();
        assert_eq!(decode_image_frame(&frame), ("image/png", raw.as_slice()));

        let svg = dir.path().join("icon.svg");
        fs::write(&svg, b"<svg/>").unwrap();
        let svg_frame = read_image_framed_sync(&svg, &[]).unwrap();
        assert_eq!(decode_image_frame(&svg_frame), ("image/svg+xml", b"<svg/>".as_slice()));

        let txt = dir.path().join("notes.txt");
        fs::write(&txt, b"hello").unwrap();
        assert!(read_image_framed_sync(&txt, &[]).is_err());
    }
}
