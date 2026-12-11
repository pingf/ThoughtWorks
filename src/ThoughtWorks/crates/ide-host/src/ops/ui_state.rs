//! Durable UI state shared by desktop windows and scoped to a remote project's host.
use crate::Host;
use ide_command::command;
use ide_core::event::{UiStateEntry, UiStateSnapshot};
use ide_core::{IdeError, IdeEvent, IdeResult};
use ide_store::kv::KvRepo;
use std::path::Path;

fn repo(host: &Host) -> KvRepo {
    KvRepo::new(ide_store::app_store(&host.data_dir))
}

/// The legacy key retains its owner path, so scope ownership remains independently
/// verifiable on the server rather than trusting a client-supplied hash.
fn owner(key: &str) -> Option<String> {
    for (index, _) in key.match_indices(':') {
        let suffix = &key[index + 1..];
        let bytes = suffix.as_bytes();
        if suffix.starts_with('/')
            || suffix.starts_with("\\\\")
            || ["ssh://", "wsl://", "devcontainer://"].iter().any(|scheme| suffix.starts_with(scheme))
            || (bytes.len() > 2
                && bytes[0].is_ascii_alphabetic()
                && bytes[1] == b':'
                && matches!(bytes[2], b'/' | b'\\'))
        {
            let path = if key.starts_with("thoughtworks.vcs.logRecent.v1:") {
                suffix.rsplit_once(':').map_or(suffix, |(root, _)| root)
            } else {
                suffix
            };
            return Some(path.strip_prefix("\\\\?\\").unwrap_or(path).replace('\\', "/"));
        }
    }
    None
}

fn permitted(host: &Host, window: &str, entry: &UiStateEntry) -> bool {
    if entry.scope == "global" {
        return owner(&entry.key).is_none();
    }
    let Some((kind, hash)) = entry.scope.split_once(':') else {
        return false;
    };
    if !matches!(kind, "project" | "repo" | "file") || hash.len() != 16 || !hash.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return false;
    }
    let Some(owner) = owner(&entry.key) else {
        return false;
    };
    if ide_store::project_key(Path::new(&owner)) != hash {
        return false;
    }
    if !host.remote_ui_state {
        return true;
    }
    let Ok(project) = host.project(window) else {
        return false;
    };
    let root = project.root.to_string_lossy().replace('\\', "/");
    let owner_path =
        owner.split_once("://").and_then(|(_, rest)| rest.find('/').map(|index| &rest[index..])).unwrap_or(&owner);
    if Path::new(owner_path).components().any(|part| matches!(part, std::path::Component::ParentDir)) {
        return false;
    }
    match kind {
        "project" => owner_path == root,
        _ => owner_path == root || owner_path.strip_prefix(&root).is_some_and(|rest| rest.starts_with('/')),
    }
}

fn visible(host: &Host, window: &str, mut snapshot: UiStateSnapshot) -> UiStateSnapshot {
    snapshot.entries.retain(|entry| permitted(host, window, entry));
    snapshot
}

pub fn read(host: &Host, window: &str) -> IdeResult<UiStateSnapshot> {
    Ok(visible(host, window, repo(host).ui_snapshot()?))
}

fn commit(
    host: &Host,
    window: &str,
    entries: Vec<UiStateEntry>,
    origin: String,
    import: bool,
) -> IdeResult<UiStateSnapshot> {
    if entries.iter().any(|entry| !permitted(host, window, entry)) {
        return Err(IdeError::new(
            ide_core::error::ErrorKind::PermissionDenied,
            "UI state scope does not belong to this window's project",
        ));
    }
    let snapshot = visible(host, window, repo(host).ui_commit(&entries, import)?);
    // The RPC sink reaches this server's client. Desktop adapters additionally broadcast
    // through the application sink, including welcome and auxiliary windows.
    host.window_sink(window).emit(IdeEvent::UiStateChanged {
        store_id: snapshot.store_id.clone(),
        revision: snapshot.revision,
        entries: snapshot.entries.clone(),
        origin,
    });
    Ok(snapshot)
}

pub fn write(host: &Host, window: &str, entries: Vec<UiStateEntry>, origin: String) -> IdeResult<UiStateSnapshot> {
    commit(host, window, entries, origin, false)
}

pub fn import(host: &Host, window: &str, entries: Vec<UiStateEntry>, origin: String) -> IdeResult<UiStateSnapshot> {
    commit(host, window, entries, origin, true)
}

#[command(trust = always)]
pub fn ui_state_read(host: &Host, window: &str) -> IdeResult<UiStateSnapshot> {
    read(host, window)
}

#[command(trust = always, desktop_body = sync)]
pub fn ui_state_write(
    host: &Host,
    window: &str,
    entries: Vec<UiStateEntry>,
    origin: String,
) -> IdeResult<UiStateSnapshot> {
    write(host, window, entries, origin)
}

#[command(trust = always, desktop_body = sync)]
pub fn ui_state_import(
    host: &Host,
    window: &str,
    entries: Vec<UiStateEntry>,
    origin: String,
) -> IdeResult<UiStateSnapshot> {
    import(host, window, entries, origin)
}

ide_command::domain!(ui_state: ui_state_import, ui_state_read, ui_state_write);
