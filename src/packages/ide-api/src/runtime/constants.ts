/** Name of the single backend → UI event (Tauri event name; payload: `IdeEvent`). */
export const IDE_EVENT = "ide://event";

/** Local event a transport emits after its event stream came back (missed events must be re-read). */
export const RECONNECTED_EVENT = "ide-api:reconnected";

/** HTTP header naming the calling window (Tauri: the webview window label). */
export const WINDOW_HEADER = "x-ide-window";

/** WebSocket query parameter naming the calling window. */
export const WINDOW_QUERY = "window";
