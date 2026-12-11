use crate::state::AppState;
use ide_command::desktop_command;
use ide_core::IdeResult;
use ide_host::ops::{bytes, fs};
use std::path::PathBuf;
use tauri::{State, Window};

/// Opens a project file with its default application (Office, PDF readers). The checks run here,
/// in the backend, instead of widening the webview's opener permissions: the window must be a
/// trusted local project and the file must lie inside it.
#[desktop_command(trust = always)]
#[tauri::command]
#[specta::specta]
pub async fn fs_open_with_system(window: Window, state: State<'_, AppState>, path: PathBuf) -> IdeResult<()> {
    if state.remote_dev.get(window.label()).is_some() {
        return Err(ide_core::IdeError::unavailable("files of a remote window open on their own machine"));
    }
    let target = fs::system_open_target(&state.host, window.label(), path)?;
    state
        .host
        .blocking(move || {
            tauri_plugin_opener::open_path(&target, None::<&str>)
                .map_err(|e| ide_core::IdeError::internal(format!("cannot open with the system application: {e}")))
        })
        .await
}

/// Raw binary counterpart of `fs_read_range`: returns `[offset: u64 LE][total: u64 LE][bytes]`
/// via `tauri::ipc::Response` without base64/JSON overhead on local desktop windows.
#[desktop_command(trust = always, bindings = none)]
#[tauri::command]
pub async fn fs_read_range_raw(path: PathBuf, offset: u64, len: u32) -> IdeResult<tauri::ipc::Response> {
    bytes::read_range_framed(path, offset, len).await.map(tauri::ipc::Response::new)
}

/// Raw binary counterpart of `fs_read_image`: returns `[mime_len: u16 LE][mime][bytes]`
/// via `tauri::ipc::Response` without base64/JSON overhead on local desktop windows.
#[desktop_command(trust = always, bindings = none)]
#[tauri::command]
pub async fn fs_read_image_raw(state: State<'_, AppState>, path: PathBuf) -> IdeResult<tauri::ipc::Response> {
    bytes::read_image_framed(&state.host, path).await.map(tauri::ipc::Response::new)
}

ide_command::desktop_domain!(fs_open_with_system);
