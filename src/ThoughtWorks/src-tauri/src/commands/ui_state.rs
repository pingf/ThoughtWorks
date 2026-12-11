//! Desktop adapters broadcast committed UI state to every window.
use crate::state::AppState;
use ide_core::event::{UiStateEntry, UiStateSnapshot};
use ide_core::{IdeEvent, IdeResult};
use ide_host::ops::ui_state;
use tauri::{Manager, Window};

pub(crate) fn ui_state_write(
    window: Window,
    entries: Vec<UiStateEntry>,
    origin: String,
) -> IdeResult<UiStateSnapshot> {
    let state = window.state::<AppState>();
    let result = ui_state::write(&state.host, window.label(), entries, origin.clone())?;
    state.sink.emit(IdeEvent::UiStateChanged {
        store_id: result.store_id.clone(),
        revision: result.revision,
        entries: result.entries.clone(),
        origin,
    });
    Ok(result)
}

pub(crate) fn ui_state_import(
    window: Window,
    entries: Vec<UiStateEntry>,
    origin: String,
) -> IdeResult<UiStateSnapshot> {
    let state = window.state::<AppState>();
    let result = ui_state::import(&state.host, window.label(), entries, origin.clone())?;
    state.sink.emit(IdeEvent::UiStateChanged {
        store_id: result.store_id.clone(),
        revision: result.revision,
        entries: result.entries.clone(),
        origin,
    });
    Ok(result)
}
