/** App, project and settings commands (OpenIDEA `src-tauri/src/commands/app.rs`). */
import { domain } from "../runtime/define.ts";
import type { AppInfo, ProjectInfo_Serialize, Settings_Serialize } from "../types/app.ts";
import type { IpcPath, LogLevel, RequestId, TaskId } from "../types/core.ts";

const { fallible, infallible } = domain("app");

export const appCommands = {
  appInfo: infallible<[], AppInfo>("app_info", []),
  openProject: fallible<[path: string], ProjectInfo_Serialize>("open_project", ["path"]),
  /** The project open in this window (a settings window: its parent's), if any. */
  projectCurrent: infallible<[], { root: IpcPath; name: string; isGit: boolean; settings: Settings_Serialize } | null>(
    "project_current",
    [],
  ),
  closeProject: infallible<[], void>("close_project", []),
  /** Effective settings for the window's project, or global settings without one. */
  settingsGet: infallible<[], Settings_Serialize>("settings_get", []),
  cancelRequest: infallible<[id: RequestId], void>("cancel_request", ["id"]),
  /**
   * Stops a background task the backend reported with `cancellable` set; false when it
   * has ended or can't be cancelled.
   */
  cancelTask: infallible<[id: TaskId], boolean>("cancel_task", ["id"]),
  /** Routes frontend logs into the backend `tracing` pipeline. */
  logFrontend: infallible<[level: LogLevel, message: string], void>("log_frontend", ["level", "message"]),
};
