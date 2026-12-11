/** App / project / settings types (OpenIDEA `bindings.ts`: `AppInfo`, `ProjectInfo_Serialize`, `Settings_Serialize`). */
import type { IpcPath } from "./core.ts";

export type WindowButton = "minimize" | "maximize" | "close";

export type WindowButtonLayout = {
  left: WindowButton[];
  right: WindowButton[];
};

export type AppInfo = {
  version: string;
  platform: string;
  windowsBuildNumber: number | null;
  configDir: IpcPath;
  dataDir: IpcPath;
  wayland: boolean;
  windowButtons: WindowButtonLayout;
};

/**
 * One section of the effective settings. Simplified: ThoughtWorks types each
 * section in full (`GeneralSettings`, `EditorSettings_Serialize`, …); the
 * generated bindings will narrow these when they replace this file.
 */
export type SettingsSection = { [key in string]: unknown };

/**
 * Effective settings (defaults ← global ← project). Top-level keys as in
 * ThoughtWorks `Settings_Serialize`; section contents are left open here.
 */
export type Settings_Serialize = {
  general: SettingsSection;
  appearance: SettingsSection;
  editor: SettingsSection;
  keymap: string;
  files: SettingsSection;
  /** Action id → bindings (`Meta+Shift+O`, chords space-separated). An empty list unbinds. */
  keymapOverrides: { [key in string]: string[] };
  customKeymaps: { [key in string]: SettingsSection };
  notifications: SettingsSection;
  /** System Settings › HTTP Proxy (global only). */
  proxy: SettingsSection;
  languages: SettingsSection;
  projectStructure: SettingsSection;
  vcs: SettingsSection;
  build: SettingsSection;
  console: SettingsSection;
  debugger: SettingsSection;
  run: SettingsSection;
  terminal: SettingsSection;
  actionsOnSave: SettingsSection;
  externalTools: SettingsSection[];
  externalDiff: SettingsSection;
  tools: { [key in string]: SettingsSection };
  languageServers: { [key in string]: SettingsSection };
  jsonSchemas: SettingsSection[];
  toolDownloads: SettingsSection;
  inspections: SettingsSection;
  spelling: SettingsSection;
  ssh: SettingsSection;
  remoteDevelopment: SettingsSection;
  deployment: SettingsSection;
  runTargets: SettingsSection[];
  cmake: SettingsSection;
  toolchains: SettingsSection[];
  agents: SettingsSection;
  mcpServer: SettingsSection;
  layouts: SettingsSection;
  agentSecurity: SettingsSection;
  scopes: SettingsSection[];
  fileColors: SettingsSection;
  database: SettingsSection;
  settingsSync: SettingsSection;
  plugins: { [key in string]: { [key in string]: unknown } };
};

export type Settings_Deserialize = {
  general?: SettingsSection;
  appearance?: SettingsSection;
  editor?: SettingsSection;
  keymap?: string;
  files?: SettingsSection;
  keymapOverrides?: { [key in string]: string[] };
  customKeymaps?: { [key in string]: SettingsSection };
  notifications?: SettingsSection;
  proxy?: SettingsSection;
  languages?: SettingsSection;
  projectStructure?: SettingsSection;
  vcs?: SettingsSection;
  build?: SettingsSection;
  console?: SettingsSection;
  debugger?: SettingsSection;
  run?: SettingsSection;
  terminal?: SettingsSection;
  actionsOnSave?: SettingsSection;
  externalTools?: SettingsSection[];
  externalDiff?: SettingsSection;
  tools?: { [key in string]: SettingsSection };
  languageServers?: { [key in string]: SettingsSection };
  jsonSchemas?: SettingsSection[];
  toolDownloads?: SettingsSection;
  inspections?: SettingsSection;
  spelling?: SettingsSection;
  ssh?: SettingsSection;
  remoteDevelopment?: SettingsSection;
  deployment?: SettingsSection;
  runTargets?: SettingsSection[];
  cmake?: SettingsSection;
  toolchains?: SettingsSection[];
  agents?: SettingsSection;
  mcpServer?: SettingsSection;
  layouts?: SettingsSection;
  agentSecurity?: SettingsSection;
  scopes?: SettingsSection[];
  fileColors?: SettingsSection;
  database?: SettingsSection;
  settingsSync?: SettingsSection;
  plugins?: { [key in string]: { [key in string]: unknown } };
};

export type Settings = Settings_Serialize | Settings_Deserialize;

export type Workspace_Serialize = {
  version: number;
  name: string;
  projects: string[];
};

export type Workspace_Deserialize = {
  version: number;
  name: string;
  projects: string[];
};

export type Workspace = Workspace_Serialize | Workspace_Deserialize;

export type UnityProjectInfo = {
  editorVersion: string | null;
  solutions: string[];
  projects: string[];
};

export type UnrealEngine = {
  id: string;
  root: string;
};

export type UnrealProjectInfo = {
  engine: UnrealEngine | null;
};

export type ProjectInfo_Serialize = {
  trusted: boolean;
  root: IpcPath;
  name: string;
  displayName: string;
  isGit: boolean;
  settings: Settings_Serialize;
  workspace?: Workspace_Serialize | null;
  unity?: UnityProjectInfo | null;
  unreal?: UnrealProjectInfo | null;
};

export type ProjectInfo_Deserialize = {
  trusted: boolean;
  root: IpcPath;
  name: string;
  displayName?: string;
  isGit: boolean;
  settings: Settings_Deserialize;
  workspace?: Workspace_Deserialize | null;
  unity?: UnityProjectInfo | null;
  unreal?: UnrealProjectInfo | null;
};

export type ProjectInfo = ProjectInfo_Serialize | ProjectInfo_Deserialize;
