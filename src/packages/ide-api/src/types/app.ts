/** App / project / settings types (OpenIDEA `bindings.ts`: `AppInfo`, `ProjectInfo_Serialize`, `Settings_Serialize`). */
import type { IpcPath } from "./core.ts";

export type AppInfo = {
  version: string;
  platform: string;
  configDir: IpcPath;
};

/**
 * One section of the effective settings. Simplified: OpenIDEA types each
 * section in full (`GeneralSettings`, `EditorSettings_Serialize`, …); the
 * generated bindings will narrow these when they replace this file.
 */
export type SettingsSection = { [key in string]: unknown };

/**
 * Effective settings (defaults ← global ← project). Top-level keys as in
 * OpenIDEA's `Settings_Serialize`; section contents are left open here.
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
  console: SettingsSection;
  debugger: SettingsSection;
  run: SettingsSection;
  terminal: SettingsSection;
  actionsOnSave: SettingsSection;
  externalTools: SettingsSection[];
  tools: { [key in string]: SettingsSection };
  languageServers: { [key in string]: SettingsSection };
  inspections: SettingsSection;
  spelling: SettingsSection;
  ssh: SettingsSection;
  deployment: SettingsSection;
  runTargets: SettingsSection[];
};

export type Settings = Settings_Serialize;

export type ProjectInfo_Serialize = {
  root: IpcPath;
  name: string;
  isGit: boolean;
  settings: Settings_Serialize;
};

export type ProjectInfo = ProjectInfo_Serialize;
