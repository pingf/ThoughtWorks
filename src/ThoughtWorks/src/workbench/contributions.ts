export * from "./contributions/registry";
export * from "./contributions/editor";
export * from "./contributions/shellServices";
export * from "./contributions/services";
export * from "./contributions/fileDecorations";
export * from "./contributions/settings";
export * from "./contributions/menus";
export * from "./contributions/vcs";
export * from "./contributions/runDebug";
export * from "./contributions/tasks";

declare module "./contributions/registry" {
  interface ToolWindowContribution {
    /**
     * Opens in the Center Top area by default (joining as a tab when other center
     * panels exist), unless the user explicitly moves it to a side slot.
     */
    defaultCenter?: boolean;
  }
}

declare module "./contributions/editor" {
  interface OpenOptions {
    /** How `selection` scrolls: centred (default), or centred only when off-screen (else minimally). */
    center?: true | "offscreen";
  }
}

/** MIME of a dragged editor tab: the payload is `{ paneId, tabId }` as JSON. */
export const EDITOR_TAB_MIME = "application/x-thoughtworks-editor-tab";
