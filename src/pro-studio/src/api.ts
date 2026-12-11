import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { open, save } from "@tauri-apps/plugin-dialog";
import type {
  AppReleaseRequest,
  BuildLogEvent,
  BuildRequest,
  BuildStateEvent,
  IssueLicenseRequest,
  IssuedLicenseRecord,
  VaultStatus,
  VerifyLicenseResult,
  WorkspaceOverview,
} from "./types";

export function isTauriRuntime(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

export const api = {
  getWorkspaceOverview: () => invoke<WorkspaceOverview>("get_workspace_overview"),
  setWorkspaceRoot: (path: string) => invoke<WorkspaceOverview>("set_workspace_root", { path }),
  saveReleaseSigningConfig: (params: {
    appleSigningIdentity: string | null;
    appleNotaryProfile: string | null;
    appleId: string | null;
    appleTeamId: string | null;
    tauriSigningKeyPath: string | null;
  }) => invoke<WorkspaceOverview>("save_release_signing_config", params),
  saveProxyConfig: (params: {
    enabled: boolean;
    url: string | null;
    noProxy: string | null;
  }) => invoke<WorkspaceOverview>("save_proxy_config", params),
  testProxyConnection: (url: string) => invoke<string>("test_proxy_connection", { url }),
  getVaultStatus: () => invoke<VaultStatus>("get_vault_status"),
  setKeyPaths: (licenseKeyPath: string | null, publisherKeyPath: string | null) =>
    invoke<VaultStatus>("set_key_paths", { licenseKeyPath, publisherKeyPath }),
  generateLicenseKey: (overwrite: boolean, syncPluginSlug: string | null) =>
    invoke<VaultStatus>("generate_license_key", { overwrite, syncPluginSlug }),
  syncLicensePub: (pluginSlug: string) => invoke<VaultStatus>("sync_license_pub", { pluginSlug }),
  generatePublisherKey: (overwrite: boolean) =>
    invoke<VaultStatus>("generate_publisher_key", { overwrite }),
  detectLocalDeviceFingerprint: (pluginSlug: string) =>
    invoke<string>("detect_local_device_fingerprint", { pluginSlug }),
  issueLicense: (req: IssueLicenseRequest) =>
    invoke<IssuedLicenseRecord>("issue_license", { req }),
  saveLicenseToFile: (path: string, token: string) =>
    invoke<string>("save_license_to_file", { path, token }),
  verifyLicense: (params: {
    token?: string | null;
    filePath?: string | null;
    publicKey?: string | null;
    pluginSlug?: string | null;
    expectedProduct?: string | null;
    expectedDevice?: string | null;
  }) => invoke<VerifyLicenseResult>("verify_license", params),
  listIssuedLicenses: () => invoke<IssuedLicenseRecord[]>("list_issued_licenses"),
  deleteIssuedLicense: (id: string) => invoke<IssuedLicenseRecord[]>("delete_issued_license", { id }),
  startPluginBuild: (req: BuildRequest) => invoke<BuildStateEvent>("start_plugin_build", { req }),
  startAppRelease: (req: AppReleaseRequest) => invoke<BuildStateEvent>("start_app_release", { req }),
  cancelPluginBuild: () => invoke<void>("cancel_plugin_build"),
  getBuildState: () => invoke<BuildStateEvent | null>("get_build_state"),
  revealPath: (path: string) => invoke<void>("reveal_path", { path }),

  onBuildLog: (handler: (event: BuildLogEvent) => void): Promise<UnlistenFn> =>
    listen<BuildLogEvent>("pro-studio://build-log", (e) => handler(e.payload)),
  onBuildState: (handler: (event: BuildStateEvent) => void): Promise<UnlistenFn> =>
    listen<BuildStateEvent>("pro-studio://build-state", (e) => handler(e.payload)),

  pickDirectory: async (title: string): Promise<string | null> => {
    const selected = await open({ title, directory: true, multiple: false });
    return typeof selected === "string" ? selected : null;
  },
  pickFile: async (
    title: string,
    filters?: Array<{ name: string; extensions: string[] }>,
  ): Promise<string | null> => {
    const selected = await open({ title, directory: false, multiple: false, filters });
    return typeof selected === "string" ? selected : null;
  },
  saveFile: async (
    title: string,
    defaultPath?: string,
    filters?: Array<{ name: string; extensions: string[] }>,
  ): Promise<string | null> => {
    const selected = await save({ title, defaultPath, filters });
    return typeof selected === "string" ? selected : null;
  },
};

export function formatBytes(bytes: number): string {
  if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(2)} MiB`;
  if (bytes >= 1024) return `${(bytes / 1024).toFixed(1)} KiB`;
  return `${bytes} B`;
}

export function formatShortDate(iso: string | null | undefined): string {
  if (!iso) return "—";
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  return d.toLocaleString("zh-CN", {
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    hour12: false,
  });
}

export function formatIsoDateOnly(iso: string | null | undefined): string {
  if (!iso) return "—";
  return iso.slice(0, 10);
}

export function errorMessage(err: unknown): string {
  if (typeof err === "string") return err;
  if (err && typeof err === "object" && "message" in err && typeof err.message === "string") {
    return err.message;
  }
  return String(err);
}
